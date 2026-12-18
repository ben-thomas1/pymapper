//! PM4xx: dead code (owned by the dead-code analysis; design: Dead code (a)-(i)). A definition
//! is dead when it is not reachable from any root (module bodies, `__main__` guards, entry
//! points, presets, public API in library mode, protocol methods, overrides of live methods).

use super::{ArgKind, ConfidenceModel, CostClass, Gate, Pass, Rule, RuleDef, Severity};

/// Rule handles.
pub mod codes {
    use super::Rule;

    /// PM401 `unused-function`.
    pub const UNUSED_FUNCTION: Rule = Rule(401);
    /// PM402 `unused-class`.
    pub const UNUSED_CLASS: Rule = Rule(402);
    /// PM403 `unused-method`.
    pub const UNUSED_METHOD: Rule = Rule(403);
    /// PM404 `unused-module`.
    pub const UNUSED_MODULE: Rule = Rule(404);
    /// PM405 `unused-import`.
    pub const UNUSED_IMPORT: Rule = Rule(405);
    /// PM406 `unused-constant`.
    pub const UNUSED_CONSTANT: Rule = Rule(406);
}

/// Shared confidence documentation for the reachability-based rules (scoring table:
/// `analysis::deadcode`).
const REACH_CONFIDENCE: &str = "100 minus how live the definition looks. 100 when nothing \
reaches it; 50 when reached only through a `possible` call (e.g. the unique-method fallback); 40 \
when it carries an unknown decorator that may register it; 50 for a method of a class with a base \
that is not loaded (it may override a framework method); 70 for open namespace access or a \
matching computed attribute on a module or class. Known prefixes and suffixes restrict matches \
to plausible receivers, including inherited methods. In application mode 30 when \
listed in `__all__` or re-exported. In library mode a public name omitted from a public module's \
`__all__` scores 70 because explicit imports still work. A public name in a private module \
scores 80. A public method outside the API scores 50 because callers may obtain instances. \
With `analysis.name-fallback`, 10 when the name occurs in its own file or in a file that imports \
it or its module, 50 when it occurs anywhere else (attribute, identifier, string). If a name \
is both called and passed as a value, the value reference carries the confidence of the scope \
that reads it, with a minimum score of 10. Recursion alone does not establish use. Every \
first-party `.py` file counts by default. A resolved certain or likely call from a reachable test \
keeps the definition live. A name mentioned only in tests scores 10 or 50 with the reason \
`used-only-in-tests`. Use `--production-only` to disregard test evidence. Callees inherit the \
confidence of their callers. With a coverage report \
(`analysis.coverage`, `--coverage`), code that ran is never reported (nor what it calls), and the \
doubt of code that never ran is divided by 3 (50 becomes 84, 80 becomes 94; reason \
`never-executed`). `check` reports findings at or above `min-confidence` (default 80).";

/// Confidence documentation of PM404.
const MODULE_CONFIDENCE: &str = "100 when no live module imports it or calls into it; 50 when \
reached only through `possible` calls or when its name occurs in another file (for instance \
`importlib.import_module(\"pkg.plugins.x\")`; `used-only-in-tests` when only test code names it); \
40 for a module outside any regular package (it \
may be run as a script) and for modules imported only from such modules. With a coverage report, a \
module that was imported is never reported and the doubt of one that never was is divided by 3 \
(40 becomes 80; reason `never-executed`). Use `--production-only` to disregard test importers.";

/// Wordings of PM401-PM403, indexed by the `USE_*` phrase constants. Name the strongest
/// evidence we have, with the full set exposed through the finding’s reason flags.
const USE: &[&str] = &[
    "has no detected use",
    "is referenced only from potentially unused code",
    "is only used by code that may be unused",
    "has no resolved callers (name appears elsewhere)",
    "has no resolved callers (name appears in its own file)",
    "has no resolved callers (name appears in a file that imports it)",
    "has only possible callers",
    "has no resolved callers (an unknown decorator may register it)",
    "has no resolved callers (may override a method of an unloaded base class)",
    "has no resolved callers (dynamic attribute access may reach it)",
    "has no resolved callers (matches a computed attribute lookup)",
    "is exported without a detected use",
    "has no detected use outside its declaration (public name outside the public API)",
    "has no detected use (public method on an instance that may escape)",
    "has no resolved callers (name appears in a config file)",
    "has no resolved callers (named with its module in a config file)",
    "has no resolved callers (name appears only in tests)",
    "is referenced as a value in reachable code",
    "inherits evidence of use from another symbol",
    "may be unused in production (resolved test caller excluded)",
    "may be reachable through a native callback",
];
/// Wordings of PM404, indexed by the `IMP_*` phrase constants.
const IMPORTED: &[&str] = &[
    "has no detected importers",
    "is imported only by potentially unused modules",
    "is only imported by modules that may be unused",
    "is not imported (name appears elsewhere)",
    "is only reached through possible calls",
    "is not imported (may be run as a script)",
    "is not imported (name appears in a config file)",
    "is not imported (name appears only in tests)",
    "may be unused in production (test importer excluded)",
    "may be imported by native code",
];

/// Phrase argument: nothing refers to the definition (no call, decorator, import or subclass;
/// no import for a module).
pub const USE_NEVER: u32 = 0;
/// Phrase argument: something refers to it, but only from code that is itself unused.
pub const USE_ONLY_UNUSED: u32 = 1;
/// Phrase argument: only reached from code that is itself in doubt (confidence below 100).
pub const USE_MAYBE_UNUSED: u32 = 2;
pub const USE_NAME_ELSEWHERE: u32 = 3;
pub const USE_NAME_SAME_FILE: u32 = 4;
pub const USE_NAME_IMPORTER: u32 = 5;
pub const USE_POSSIBLE: u32 = 6;
pub const USE_DECORATED: u32 = 7;
pub const USE_EXTERNAL_BASE: u32 = 8;
pub const USE_DYNAMIC: u32 = 9;
pub const USE_DYNAMIC_PREFIX: u32 = 10;
pub const USE_EXPORTED: u32 = 11;
pub const USE_LIBRARY_PUBLIC: u32 = 12;
pub const USE_API_METHOD: u32 = 13;
pub const USE_CONFIG_NAME: u32 = 14;
pub const USE_CONFIG_LINKED: u32 = 15;
/// Phrase argument: its name occurs only in test code.
pub const USE_TESTS: u32 = 16;
pub const USE_VALUE: u32 = 17;
pub const USE_INHERITED: u32 = 18;
pub const USE_TEST_CALLER: u32 = 19;
pub const USE_NATIVE: u32 = 20;

/// PM404 phrase for a module with no detected importers.
pub const IMP_NEVER: u32 = 0;
pub const IMP_ONLY_UNUSED: u32 = 1;
pub const IMP_MAYBE_UNUSED: u32 = 2;
pub const IMP_NAME_ELSEWHERE: u32 = 3;
pub const IMP_POSSIBLE: u32 = 4;
pub const IMP_SCRIPT_LIKE: u32 = 5;
pub const IMP_CONFIG_NAME: u32 = 6;
pub const IMP_TESTS: u32 = 7;
pub const IMP_TEST_IMPORTER: u32 = 8;
pub const IMP_NATIVE: u32 = 9;

/// Confidence reasons of PM401-PM406 findings ([`super::Finding::reasons`] bits).
pub mod reason {
    /// Nothing refers to it at all.
    pub const NO_REFERENCES: u32 = 1 << 0;
    /// Referenced (call, decorator, import, subclass) only from code that is itself in doubt.
    pub const ONLY_USED_BY_UNUSED_CODE: u32 = 1 << 1;
    /// Its name occurs in its own file.
    pub const NAME_IN_SAME_FILE: u32 = 1 << 2;
    /// Its name occurs in a file that imports it or its module.
    pub const NAME_IN_IMPORTER: u32 = 1 << 3;
    /// Its name occurs in some other file.
    pub const NAME_ELSEWHERE: u32 = 1 << 4;
    /// Reached only through `possible` calls (unique-method fallback).
    pub const POSSIBLE_CALL_ONLY: u32 = 1 << 5;
    /// Its module namespace or receiver is accessed dynamically.
    pub const MODULE_DYNAMIC_ACCESS: u32 = 1 << 6;
    /// A loaded base class performs name-based dispatch.
    pub const DYNAMIC_BASE: u32 = 1 << 7;
    /// Its name starts with the constant prefix of a dynamic `getattr` (`f"_dt_{x}"`).
    pub const GETATTR_PREFIX: u32 = 1 << 8;
    /// Carries a decorator that may register it.
    pub const UNKNOWN_DECORATOR: u32 = 1 << 9;
    /// Method of a class with a base that is not loaded.
    pub const EXTERNAL_BASE: u32 = 1 << 10;
    /// Application mode: listed in `__all__` or re-exported.
    pub const EXPORTED: u32 = 1 << 11;
    /// Library mode: a public name outside the public API (not in `__all__`, private module).
    pub const LIBRARY_PUBLIC_NOT_IN_ALL: u32 = 1 << 12;
    /// Library mode: a public method of a class outside the public API.
    pub const LIBRARY_API_METHOD: u32 = 1 << 13;
    /// Named in a non-Python config file (YAML, TOML, JSON, ...).
    pub const CONFIG_REFERENCE: u32 = 1 << 14;
    /// Its dotted path occurs in a string literal.
    pub const STRING_REFERENCE: u32 = 1 << 15;
    /// A module outside any regular package (may be run as a script).
    pub const SCRIPT_LIKE: u32 = 1 << 16;
    /// PM405: another module star-imports the file.
    pub const STAR_IMPORTED: u32 = 1 << 17;
    /// PM405: an application-mode `__init__.py` re-export.
    pub const INIT_REEXPORT: u32 = 1 << 18;
    /// PM405: in an `__init__.py`.
    pub const PACKAGE_INIT: u32 = 1 << 19;
    /// PM405: a submodule import in an `__init__.py` (often for side effects).
    pub const INIT_SUBMODULE: u32 = 1 << 20;
    /// PM405: under `if TYPE_CHECKING:`.
    pub const TYPE_CHECKING_IMPORT: u32 = 1 << 21;
    /// PM405: another conditional import.
    pub const CONDITIONAL_IMPORT: u32 = 1 << 22;
    /// Overrides a method of a third-party or stdlib base class (a framework hook).
    pub const EXTERNAL_OVERRIDE: u32 = 1 << 23;
    /// Its name occurs only in test code (test files, importable or not): test-only API.
    pub const USED_ONLY_IN_TESTS: u32 = 1 << 24;
    /// The coverage report (`analysis.coverage`) shows that its code never ran.
    pub const NEVER_EXECUTED: u32 = 1 << 25;
    /// Read as a value in reachable code despite another call from unreachable code.
    pub const VALUE_REFERENCE: u32 = 1 << 26;
    /// Module-level public name which a computed `__all__` may export.
    pub const DYNAMIC_EXPORTS: u32 = 1 << 27;
    /// Its name ends with the literal suffix of a computed attribute lookup.
    pub const GETATTR_SUFFIX: u32 = 1 << 28;
    /// Production-only review set aside a resolved call from a test.
    pub const TEST_CALLER: u32 = 1 << 29;
    /// Production-only review set aside an import from a test.
    pub const TEST_IMPORTER: u32 = 1 << 30;
    /// A known Python/native boundary or a matching native module and attribute.
    pub const NATIVE_CALLBACK: u32 = 1 << 31;

    /// What a confidence reason means (the names `check` prints).
    pub fn description(name: &str) -> &'static str {
        match name {
            "no-references" => "no reference found in the analysed inputs",
            "only-used-by-unused-code" => "known references come from code that may itself be unused",
            "name-in-same-file" => "its name occurs elsewhere in its own file (not as a resolved call)",
            "name-in-importer" => "its name occurs in a file that imports it or its module",
            "name-elsewhere" => "its name occurs in some other file (attribute, identifier, string, config)",
            "possible-call-only" => "only speculative call targets link to this definition",
            "module-dynamic-access" => "its module namespace or receiver is accessed dynamically",
            "dynamic-base" => "a loaded base class performs name-based dispatch",
            "getattr-prefix" => "its name starts with the constant prefix of a dynamic getattr",
            "getattr-suffix" => "its name ends with the constant suffix of a dynamic getattr",
            "unknown-decorator" => "it carries a decorator that may register it",
            "external-base" => "a method of a class whose base is not loaded (may override a framework method)",
            "exported" => "listed in __all__ or re-exported",
            "library-public-not-in-all" => "a public name outside the wildcard exports or in a private module (library mode)",
            "library-api-method" => "a public method of a class outside the public API (library mode)",
            "config-reference" => "named in a config file (YAML, TOML, JSON, ...)",
            "string-reference" => "its dotted path occurs in a string literal",
            "script-like" => "a module outside any regular package (may be run as a script)",
            "star-imported" => "another module star-imports this file",
            "init-reexport" => "an __init__.py re-export (application mode)",
            "package-init" => "in an __init__.py",
            "init-submodule" => "a submodule import in an __init__.py (often for side effects)",
            "type-checking-import" => "under `if TYPE_CHECKING:`",
            "conditional-import" => "a conditional import",
            "external-override" => "overrides a method of a third-party or stdlib base class",
            "used-only-in-tests" => "only test code provides weak name evidence",
            "never-executed" => "the coverage report lists its code as unexecuted",
            "value-reference" => "reachable code also reads the name as a value (for example a callback)",
            "dynamic-exports" => "the module computes __all__ and may export this import",
            "test-caller" => "a test calls it through a certain or likely edge excluded from production review",
            "native-callback" => "native code may reach the module or symbol without a Python call site",
            "test-importer" => "a test imports this module, excluded from production review",
            _ => "",
        }
    }

    /// Names of the bits, lowest first (as rendered in output).
    pub const NAMES: &[&str] = &[
        "no-references",
        "only-used-by-unused-code",
        "name-in-same-file",
        "name-in-importer",
        "name-elsewhere",
        "possible-call-only",
        "module-dynamic-access",
        "dynamic-base",
        "getattr-prefix",
        "unknown-decorator",
        "external-base",
        "exported",
        "library-public-not-in-all",
        "library-api-method",
        "config-reference",
        "string-reference",
        "script-like",
        "star-imported",
        "init-reexport",
        "package-init",
        "init-submodule",
        "type-checking-import",
        "conditional-import",
        "external-override",
        "used-only-in-tests",
        "never-executed",
        "value-reference",
        "dynamic-exports",
        "getattr-suffix",
        "test-caller",
        "test-importer",
        "native-callback",
    ];
}

const SYMBOL_USE: &[ArgKind] = &[ArgKind::Symbol, ArgKind::Phrase(USE)];

const CONSTANT_USE: &[&str] = &[
    "has no detected use",
    "may be part of a public library API",
    "is omitted from __all__ but may be imported directly",
    "may be accessed dynamically",
    "may be used through a wildcard import",
    "is named in configuration",
    "is referenced only by tests",
    "has no detected production use (test reference excluded)",
];

pub(super) const RULES: &[RuleDef] = &[
    RuleDef {
        code: codes::UNUSED_FUNCTION.0,
        name: "unused-function",
        summary: "Module-level or nested function with no detected live use",
        message: "function `{0}` {1}",
        args: SYMBOL_USE,
        explanation: "The function is not reachable from any root: nothing live calls it, references \
it, re-exports it or registers it (decorator entry points, presets).\n\n\
Fix: check for external callers, then remove it or declare how it is used (`[entrypoints]`, a preset, `__all__`).",
        fix: "verify callers of `{0}` before removing it, or declare how it is used (`[entrypoints]`, a preset, `__all__`)",
        severity: Severity::Warning,
        default_enabled: true,
        cost: CostClass::Graph,
        gate: Gate::None,
        pass: Pass::DeadCode,
        thresholds: &[],
        confidence: ConfidenceModel::Scored(REACH_CONFIDENCE),
    },
    RuleDef {
        code: codes::UNUSED_CLASS.0,
        name: "unused-class",
        summary: "Class with no detected live use",
        message: "class `{0}` {1}",
        args: SYMBOL_USE,
        explanation: "No live code instantiates, subclasses or references the class, and no \
entry-point rule (base class, decorator, name) marks it as used. While PM402 is enabled, its \
methods are not reported separately unless they look less live than the class (higher \
confidence); suppressing the class finding (inline or `per-file-ignores`) hides them too.\n\n\
Fix: check for external callers, then remove it or declare how it is used (`[entrypoints]`, a preset, `__all__`).",
        fix: "verify callers of `{0}` before removing it, or declare how it is used (`[entrypoints]`, a preset, `__all__`)",
        severity: Severity::Warning,
        default_enabled: true,
        cost: CostClass::Graph,
        gate: Gate::None,
        pass: Pass::DeadCode,
        thresholds: &[],
        confidence: ConfidenceModel::Scored(REACH_CONFIDENCE),
    },
    RuleDef {
        code: codes::UNUSED_METHOD.0,
        name: "unused-method",
        summary: "Method of a live class with no detected live call",
        message: "method `{0}` {1}",
        args: SYMBOL_USE,
        explanation: "The class is live but this method is never called through the class, its \
instances, `self` / `cls` / `super()`, or as an override of a live method in a base class. \
Dunder and protocol methods are always live.\n\n\
Fix: check for external callers, then remove it or declare how it is used.",
        fix: "verify dispatch and framework hooks before removing `{0}`, or declare how it is used",
        severity: Severity::Warning,
        default_enabled: true,
        cost: CostClass::Graph,
        gate: Gate::None,
        pass: Pass::DeadCode,
        thresholds: &[],
        confidence: ConfidenceModel::Scored(REACH_CONFIDENCE),
    },
    RuleDef {
        code: codes::UNUSED_MODULE.0,
        name: "unused-module",
        summary: "First-party module that nothing imports and that is not an entry point",
        message: "module `{0}` {1}",
        args: &[ArgKind::Symbol, ArgKind::Phrase(IMPORTED)],
        explanation: "No first-party module imports it, it is not a script or `__main__` module, \
not an entry point, and (in library mode) not part of the public package. Test modules are \
usually entry points via the `pytest` preset. Packages (`__init__.py`) are never reported. \
While PM404 is enabled, the module's defs and imports are reported only when they look less \
live than the module (higher confidence); suppressing the module finding (`ignore[PM404]` on \
line 1 or `per-file-ignores`) hides them too.\n\n\
Fix: delete the module, or declare it as an entry point.",
        fix: "check dynamic and external imports before removing module `{0}`, or declare it as an entry point",
        severity: Severity::Warning,
        default_enabled: true,
        cost: CostClass::Graph,
        gate: Gate::None,
        pass: Pass::DeadCode,
        thresholds: &[],
        confidence: ConfidenceModel::Scored(MODULE_CONFIDENCE),
    },
    RuleDef {
        code: codes::UNUSED_IMPORT.0,
        name: "unused-import",
        summary: "Import that neither its module nor any importer of that module uses",
        message: "import `{0}` has no detected use",
        args: &[ArgKind::Name],
        explanation: "Unlike per-file linters, this also follows re-exports: an import counts as used \
when another module imports the name from here or accesses it as `module.name`. A shadowing \
parameter or simple reassignment, an unrelated attribute, a docstring or printed string does \
not count as a read. Quoted annotations and literal lookups can still supply evidence. Imports listed \
in `__all__` (including public names selected from `dir()`), the `import x as x` idiom, `__init__.py` re-exports in library mode, star \
imports, `__future__` imports and `try`/`except ImportError` fallbacks are kept. \
`--production-only` excludes test files as consumers. PM405 skips text snippets in `test-examples/` \
unless you request them directly. Scripts with a main guard, module-level call, shebang or executable \
permissions are still checked.\n\n\
Fix: delete the import, or add the name to `__all__` if it is part of the module's API.",
        fix: "delete the import of `{0}`, or add `{0}` to `__all__` if it is part of the module's API",
        severity: Severity::Warning,
        default_enabled: true,
        cost: CostClass::Graph,
        gate: Gate::None,
        pass: Pass::DeadCode,
        thresholds: &[],
        confidence: ConfidenceModel::Scored(
            "100 when no module uses the name, minus: 30 when the importing module uses dynamic \
access (`globals()`, `vars()`, `getattr`, `__getattr__`), 30 for public imports when the module's \
computed `__all__` is uncertain (`dynamic-exports`), 40 when another module star-imports it \
(public names), 40 when another file mentions both the name and the module without importing it \
(string references such as `mock.patch(\"pkg.mod.name\")`), 30 for a public name implicitly \
re-exported by a library wrapper of the matching private stdlib extension (e.g. `ssl` and `_ssl`), \
30 for an application-mode \
`__init__.py` re-export, 20 in an `__init__.py` (20 more for a submodule import, often made for \
its side effects), 50 under `if TYPE_CHECKING:`, 10 for another conditional import."),
    },
    RuleDef {
        code: codes::UNUSED_CONSTANT.0,
        name: "unused-constant",
        summary: "Module constant with no detected use",
        message: "constant `{0}` {1}",
        args: &[ArgKind::Name, ArgKind::Phrase(CONSTANT_USE)],
        explanation: "Select PM406 to check uppercase module names assigned one scalar literal. \
Simple annotations with an initializer are supported. Rebindings, conditional assignments, \
unpacking, calls, computed initializers and annotations without a value are skipped. \
Explicit exports, lexical reads, direct imports and resolved module attributes count as uses. \
External callers, dynamic lookups and configuration can still escape detection.\n\n\
Fix: check external and dynamic consumers before changing the declaration.",
        fix: "check external and dynamic uses of `{0}` before changing the declaration",
        severity: Severity::Warning,
        default_enabled: false,
        cost: CostClass::Graph,
        gate: Gate::None,
        pass: Pass::DeadCode,
        thresholds: &[],
        confidence: ConfidenceModel::Scored(
            "100 without a detected use in application mode. Public library names score 30, \
or 70 when omitted from a static __all__. Possible dynamic access, wildcard imports, bare \
configuration references and test-only references cap confidence at 50.",
        ),
    },
];
