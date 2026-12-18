<!-- Generated from crates/pymapper-core/src/rules by rules::render_markdown. Do not edit; regenerate with `PYMAPPER_BLESS=1 cargo test -p pymapper-core rules::tests::docs_up_to_date`. -->

# pymapper rules

Every finding belongs to a rule with a code `PMxxx`. Codes are grouped by category in ranges of
one hundred.

## Selecting rules

`pymapper check` runs the stable rules marked **on**. Use `--all` for every stable rule,
`--preview` to include default-enabled preview rules, or `--all --preview` for everything.
Preview rules have known limitations. Each links to the relevant issue below.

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

| range | category | rules |
|-------|----------|-------|
| PM1xx | [Complexity and size](#complexity-and-size) | 7 |
| PM2xx | [Coupling](#coupling) | 4 |
| PM3xx | [Import cycles and layering](#import-cycles-and-layering) | 4 |
| PM4xx | [Dead code](#dead-code) | 6 |
| PM5xx | [Duplication](#duplication) | 1 |
| PM6xx | [Dependencies](#dependencies) | 4 |

Codes PM000-PM099 and PM700-PM999 are unassigned.

## All rules

| code | name | selector | severity | status | default | cost | confidence | summary |
|------|------|----------|----------|--------|---------|------|------------|---------|
| [PM101](#pm101-complex-function) | `complex-function` | `complexity` | warning | stable | on | O(n) | 100 | Function with a McCabe cyclomatic complexity above `max-mccabe` |
| [PM102](#pm102-cognitive-complexity) | `cognitive-complexity` | `complexity` | warning | stable | on | O(n) | 100 | Function with a cognitive complexity above `max-cognitive` |
| [PM103](#pm103-deep-nesting) | `deep-nesting` | `complexity` | warning | stable | on | O(n) | 100 | Function whose blocks nest deeper than `max-nesting` |
| [PM104](#pm104-long-function) | `long-function` | `complexity` | warning | stable | on | O(n) | 100 | Function longer than `max-function-loc` lines, docstrings excluded |
| [PM105](#pm105-too-many-parameters) | `too-many-parameters` | `complexity` | warning | stable | on | O(n) | 100 | Function with more than `max-params` parameters |
| [PM106](#pm106-low-maintainability) | `low-maintainability` | `complexity` | info | stable | off | O(n) | 100 | Function with a maintainability index below `min-maintainability` |
| [PM107](#pm107-long-module) | `long-module` | `complexity` | info | stable | on | O(n) | 100 | Module longer than `max-module-loc` lines, docstrings excluded |
| [PM201](#pm201-high-fan-out) | `high-fan-out` | `coupling` | warning | stable | on | O(V+E) | 100 | Module importing more than `max-fan-out` distinct first-party modules |
| [PM202](#pm202-main-sequence-distance) | `main-sequence-distance` | `coupling` | info | stable | off | O(V+E) | 100 | Coupled module far from the main sequence (distance above `max-distance`) |
| [PM203](#pm203-god-module) | `god-module` | `coupling` | warning | stable | on | O(V+E) | 100 | Module that is both large (`max-module-symbols`) and highly coupled (`max-module-coupling`) |
| [PM204](#pm204-god-class) | `god-class` | `coupling` | warning | preview | with `--preview` | O(V+E) | 100 | Class that is both complex (`max-class-wmc`) and uses many other classes (`max-class-fan-out`) |
| [PM301](#pm301-import-cycle) | `import-cycle` | `cycles` | warning | preview | with `--preview` | O(V+E) | 100 | Modules that import each other, directly or indirectly |
| [PM302](#pm302-layer-violation) | `layer-violation` | `contracts` | error | stable | on | O(V+E) | 100 | Import from a lower layer into a higher one, breaking a `layers` contract |
| [PM303](#pm303-forbidden-import) | `forbidden-import` | `contracts` | error | stable | on | O(V+E) | 100 | Import breaking a `forbidden` contract |
| [PM304](#pm304-independence-violation) | `independence-violation` | `contracts` | error | preview | with `--preview` | O(V+E) | 100 | Import between modules of an `independence` contract |
| [PM401](#pm401-unused-function) | `unused-function` | `deadcode` | warning | preview | with `--preview` | O(V+E) | scored | Module-level or nested function with no detected live use |
| [PM402](#pm402-unused-class) | `unused-class` | `deadcode` | warning | preview | with `--preview` | O(V+E) | scored | Class with no detected live use |
| [PM403](#pm403-unused-method) | `unused-method` | `deadcode` | warning | preview | with `--preview` | O(V+E) | scored | Method of a live class with no detected live call |
| [PM404](#pm404-unused-module) | `unused-module` | `deadcode` | warning | preview | with `--preview` | O(V+E) | scored | First-party module that nothing imports and that is not an entry point |
| [PM405](#pm405-unused-import) | `unused-import` | `imports` | warning | preview | with `--preview` | O(V+E) | scored | Import that neither its module nor any importer of that module uses |
| [PM406](#pm406-unused-constant) | `unused-constant` | `deadcode` | warning | preview | off | O(V+E) | scored | Module constant with no detected use |
| [PM501](#pm501-duplicate-code) | `duplicate-code` | `duplicates` | info | preview | off | expensive | scored | Block of code with a similar token sequence elsewhere |
| [PM601](#pm601-undeclared-dependency) | `undeclared-dependency` | `dependencies` | error | stable | on | O(n) | scored | Import of a third-party distribution not declared in `pyproject.toml` |
| [PM602](#pm602-unused-dependency) | `unused-dependency` | `dependencies` | warning | preview | with `--preview` | O(n) | scored | Declared dependency with no detected import or runtime use |
| [PM603](#pm603-private-import) | `private-import` | `dependencies` | warning | stable | on | O(n) | 100 | Import of a private module or name of a third-party package |
| [PM604](#pm604-transitive-dependency) | `transitive-dependency` | `dependencies` | warning | preview | off | O(n) | scored | Import of a distribution installed only as a dependency of a dependency |

## Complexity and size

### PM101 complex-function

Function with a McCabe cyclomatic complexity above `max-mccabe`.

- Message: `<symbol> is too complex (McCabe <int> > <int>)`
- Severity: warning
- Default: on
- Cost: O(n)
- Threshold: `thresholds.max-mccabe` (reported above; default 10)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `extract branches of <symbol> into helpers, use a dispatch table or return early, to bring McCabe from <int> to <int> or less`

McCabe complexity counts the independent paths through a function, exactly as ruff's C901 / PyCQA mccabe: 1, plus one per `if`, `elif`, `for`, `while`, `except` handler, `try`-`else`, nested function and `match` case (minus one when the last case is an irrefutable, unguarded pattern). The parent's total includes the full score of each nested function, including methods of nested classes. Use `pymapper explain` to see the breakdown. Boolean operators, conditional expressions, comprehensions, `with` and `assert` are excluded.

Fix: extract branches into well-named helpers, replace `if`/`elif` chains with a dispatch table, or return early.

Suppress on a line with `# pymapper: ignore[PM101]`.

### PM102 cognitive-complexity

Function with a cognitive complexity above `max-cognitive`.

- Message: `<symbol> is hard to understand (cognitive complexity <int> > <int>)`
- Severity: warning
- Default: on
- Cost: O(n)
- Threshold: `thresholds.max-cognitive` (reported above; default 15)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `flatten <symbol> with guard clauses and extract nested blocks, to bring cognitive complexity from <int> to <int> or less`

Cognitive complexity (SonarSource) weights control flow by how deeply it is nested: `if`, conditional expressions, `match`, `for`, `while` and `except` cost one plus the current nesting level; `elif` and `else` cost one; each run of like boolean operators costs one; direct recursion costs one. Each operand of a conditional expression adds a nesting level. Nested functions and lambdas count toward their parent at the enclosing depth plus one.

Fix: flatten nesting with guard clauses, extract nested blocks into functions, and simplify boolean conditions.

Suppress on a line with `# pymapper: ignore[PM102]`.

### PM103 deep-nesting

Function whose blocks nest deeper than `max-nesting`.

- Message: `<symbol> nests blocks <int> levels deep (> <int>)`
- Severity: warning
- Default: on
- Cost: O(n)
- Threshold: `thresholds.max-nesting` (reported above; default 4)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `return or continue early in <symbol> and move inner blocks into helpers, to nest at most <int> levels (now <int>)`

The maximum depth of nested compound statements (`if`, `for`, `while`, `try`, `with`, `match`) inside a function body. Deeply nested code is hard to follow and usually mixes several responsibilities.

Fix: return or `continue` early, and move inner blocks into helper functions.

Suppress on a line with `# pymapper: ignore[PM103]`.

### PM104 long-function

Function longer than `max-function-loc` lines, docstrings excluded.

- Message: `<symbol> is <int> lines excluding docstrings (> <int>)`
- Severity: warning
- Default: on
- Cost: O(n)
- Threshold: `thresholds.max-function-loc` (reported above; default 100)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `split <symbol> along its steps into functions of at most <int> lines (now <int>)`

Lines of the function's inclusive span, from its first decorator or `def` to its last line, minus the lines of its docstring and of the docstrings of functions and classes nested in it. Blank lines and comments count. A docstring is the first statement in a body when it consists of one or more adjacent plain string literals on their own lines, including any grouping parentheses. Bytes, f-strings and other expressions count as code.

Fix: split the function along its steps.

Suppress on a line with `# pymapper: ignore[PM104]`.

### PM105 too-many-parameters

Function with more than `max-params` parameters.

- Message: `<symbol> takes <int> parameters (> <int>)`
- Severity: warning
- Default: on
- Cost: O(n)
- Threshold: `thresholds.max-params` (reported above; default 7)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `group related parameters of <symbol> into a dataclass, or split it, to take at most <int> (now <int>)`

Counts every parameter (positional-only, regular, `*args`, keyword-only, `**kwargs`) except a leading `self` / `cls` of a method. Many parameters make calls hard to read and suggest the function does too much.

Fix: group related parameters into a dataclass, or split the function.

Suppress on a line with `# pymapper: ignore[PM105]`.

### PM106 low-maintainability

Function with a maintainability index below `min-maintainability`.

- Message: `<symbol> has a low maintainability index (<real> < <real>)`
- Severity: info
- Default: off
- Cost: O(n)
- Threshold: `thresholds.min-maintainability` (reported below; default 10)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `reduce the size and complexity of <symbol> (index <real>, limit <real>; see PM101 and PM104)`

Maintainability index on a 0-100 scale: `clamp((171 - 5.2 ln V - 0.23 CC - 16.2 ln LOC) * 100 / 171, 0, 100)`, where V is the Halstead volume, CC the McCabe complexity and LOC the line count. It blends size and complexity into one number and is best used to rank code, which is why the rule is off by default.

Fix: reduce the function's size and complexity (see PM101 and PM104).

Suppress on a line with `# pymapper: ignore[PM106]`.

### PM107 long-module

Module longer than `max-module-loc` lines, docstrings excluded.

- Message: `module <symbol> is <int> lines excluding docstrings (> <int>)`
- Severity: info
- Default: on
- Cost: O(n)
- Threshold: `thresholds.max-module-loc` (reported above; default 1000)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `split module <symbol> (<int> lines) into a package of focused modules of at most <int> lines`

Lines of the module file minus the lines of every docstring in it (the module's, and those of its classes and functions, as for PM104). Blank lines and comments count. Very long modules are hard to navigate and usually hold several unrelated concerns.

Fix: split the module into a package of focused modules.

Suppress on a line with `# pymapper: ignore[PM107]`.


## Coupling

### PM201 high-fan-out

Module importing more than `max-fan-out` distinct first-party modules.

- Message: `module <symbol> imports <int> first-party modules (> <int>)`
- Severity: warning
- Default: on
- Cost: O(V+E)
- Threshold: `thresholds.max-fan-out` (reported above; default 30)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `move unrelated responsibilities of <symbol> into separate modules, or depend on a narrower facade, to import at most <int> first-party modules (now <int>)`

Efferent coupling: the number of distinct first-party modules a module imports (at any scope, `if TYPE_CHECKING:` imports excluded). A module that depends on many others breaks whenever any of them changes and is hard to test in isolation.

Fix: move unrelated responsibilities into separate modules, or depend on a narrower facade.

Suppress on a line with `# pymapper: ignore[PM201]`.

### PM202 main-sequence-distance

Coupled module far from the main sequence (distance above `max-distance`).

- Message: `module <symbol> is far from the main sequence (D <real> > <real>; abstractness <real>, instability <real>)`
- Severity: info
- Default: off
- Cost: O(V+E)
- Threshold: `thresholds.max-distance` (reported above; default 0.7)
- Threshold: `thresholds.distance-min-coupling` (parameter; default 10)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `if <symbol> is concrete and widely used (abstractness <real>, instability <real>), put an abstract interface between it and its dependants; if it is an unused abstraction, remove or merge it`

Robert C. Martin's package metrics, per module. Afferent coupling Ca is the number of distinct first-party modules importing the module, efferent coupling Ce the number it imports (`if TYPE_CHECKING:` imports excluded). Instability is `I = Ce / (Ca + Ce)`; abstractness `A` is the share of its classes that are abstract (an `ABC` / `Protocol` base, an `ABCMeta` metaclass, or an `@abstractmethod`). The distance from the main sequence is `D = |A + I - 1|`. Near `A = 0, I = 0` lies the zone of pain (concrete code many modules depend on: every change ripples); near `A = 1, I = 1` the zone of uselessness (abstractions nobody uses). Only modules with `Ca + Ce` of at least `distance-min-coupling` are judged: for barely coupled modules the ratios mean little. The rule is a ranking aid, which is why it is off by default.

Fix: in the zone of pain, put an abstract interface between the module and its dependants; in the zone of uselessness, remove or merge unused abstractions.

Suppress on a line with `# pymapper: ignore[PM202]`.

### PM203 god-module

Module that is both large (`max-module-symbols`) and highly coupled (`max-module-coupling`).

- Message: `module <symbol> defines <int> classes and functions (> <int>) and is coupled to <int> modules (> <int>)`
- Severity: warning
- Default: on
- Cost: O(V+E)
- Threshold: `thresholds.max-module-symbols` (reported above; default 80)
- Threshold: `thresholds.max-module-coupling` (reported above; default 25)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `split <symbol> along its responsibilities so that each dependant imports only the part it needs`

A module with more classes and functions (methods and nested functions included) than `max-module-symbols` whose total coupling `Ca + Ce` (distinct first-party modules importing it plus distinct first-party modules it imports, `if TYPE_CHECKING:` imports excluded) exceeds `max-module-coupling`. Such a module gathers many responsibilities and sits in the middle of the import graph, so most changes touch it and it touches most of the code base.

Fix: split the module along its responsibilities so that each dependant imports only the part it needs.

Suppress on a line with `# pymapper: ignore[PM203]`.

### PM204 god-class

Class that is both complex (`max-class-wmc`) and uses many other classes (`max-class-fan-out`).

- Message: `class <symbol> is a god class (WMC <int> > <int>, uses <int> other classes > <int>)`
- Severity: warning
- Default: with `--preview`
- [Preview](../ISSUES.md#f9-output-metric-and-query-defects). Guessed call targets can inflate class coupling.
- Cost: O(V+E)
- Threshold: `thresholds.max-class-wmc` (reported above; default 47)
- Threshold: `thresholds.max-class-fan-out` (reported above; default 5)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `move behaviour of <symbol> next to the data it uses (into the classes it calls), and split it along groups of methods that share state`

After Lanza and Marinescu's detection strategy. WMC (weighted methods per class) is the sum of the McCabe complexities of the class's methods and class-level statements; the class fan-out is the number of distinct other classes whose constructors or methods the class's methods call. It includes possible call targets and excludes override-only links, calls into the class itself and calls to plain functions. A class above both `max-class-wmc` and `max-class-fan-out` centralises behaviour and reaches into many collaborators instead of delegating to them.

Fix: move behaviour next to the data it uses (into the collaborating classes), and split the class along groups of methods that share state.

Suppress on a line with `# pymapper: ignore[PM204]`.


## Import cycles and layering

### PM301 import-cycle

Modules that import each other, directly or indirectly.

- Message: `import cycle (<int> [module | modules]): <symbol> -> <symbol> -> ...`
- Severity: warning
- Default: with `--preview`
- [Preview](../ISSUES.md#f4-import-cycles-mix-eager-deferred-and-type-only-edges). A cycle can close through deferred imports and missing submodules.
- Cost: O(V+E)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `remove a dependency in the cycle or move shared code into a lower-level module`

One finding per strongly connected component of first-party imports. The example chain prefers an eager cycle when available. Eager imports can expose partially initialised modules, but a cycle alone cannot prove a runtime error. Guarded, function-local and explicit lazy imports still form dependencies. Type-only imports are excluded unless `analysis.type-checking-cycles` is set. Stubs (`.pyi`) are excluded. JSON reports every member, the number participating in eager cycles and the example chain with timing and source sites.

Fix: remove a dependency or move shared code into a lower-level module. Moving an import into a function can defer it while leaving the dependency intact.

Suppress on a line with `# pymapper: ignore[PM301]`.

### PM302 layer-violation

Import from a lower layer into a higher one, breaking a `layers` contract.

- Message: `<symbol> imports higher layer <symbol> (contract <contract>)`
- Severity: error
- Default: on
- Cost: O(V+E)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `move the code <symbol> needs from <symbol> down a layer, or pass it in from the higher layer (contract <contract>)`

A `kind = "layers"` contract lists layers from highest to lowest: a layer may import lower layers, never higher ones. With `containers`, each container has its own layers and imports between containers are not checked. Reported at each violating import (sibling imports under `independent-siblings` are PM304). With `transitive = true`, an import of a module outside the contract that leads to a higher layer through other such modules counts too; the message names the higher-layer module reached. Stub files (`.pyi`) are not checked.

Fix: move the imported code down a layer, or pass it in from the higher layer (dependency injection, callbacks).

Suppress on a line with `# pymapper: ignore[PM302]`.

### PM303 forbidden-import

Import breaking a `forbidden` contract.

- Message: `<symbol> imports forbidden module <name> (contract <contract>)`
- Severity: error
- Default: on
- Cost: O(V+E)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `remove the import of <name> from <symbol>, or move the code that needs it out of <symbol> (contract <contract>)`

A `kind = "forbidden"` contract forbids its `source` modules (and their submodules) from importing its `forbidden` modules, which may be first- or third-party. Modules that are not analysed match unresolved imports by dotted prefix. Reported at each violating import; with `transitive = true` also at imports that lead to a forbidden module through modules outside the contract. Stub files (`.pyi`) are not checked.

Fix: remove the dependency, or move the code that needs it out of the source modules.

Suppress on a line with `# pymapper: ignore[PM303]`.

### PM304 independence-violation

Import between modules of an `independence` contract.

- Message: `<symbol> imports <symbol>, which must stay independent (contract <contract>)`
- Severity: error
- Default: with `--preview`
- [Preview](../ISSUES.md#f14-transitive-sibling-independence-violations-are-missed). Transitive imports between independent siblings can escape detection.
- Cost: O(V+E)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `move the code <symbol> uses from <symbol> into a separate module both may import (contract <contract>)`

A `kind = "independence"` contract lists modules that may not import one another (submodules included); the same applies to siblings within a layer of a `layers` contract with `independent-siblings`. Reported at each violating import; with `transitive = true` also at imports that lead to another listed module through modules outside the contract. Stub files (`.pyi`) are not checked.

Fix: move the shared code into a separate module that both may import.

Suppress on a line with `# pymapper: ignore[PM304]`.


## Dead code

### PM401 unused-function

Module-level or nested function with no detected live use.

- Message: `function <symbol> [has no detected use | is referenced only from potentially unused code | is only used by code that may be unused | has no resolved callers (name appears elsewhere) | has no resolved callers (name appears in its own file) | has no resolved callers (name appears in a file that imports it) | has only possible callers | has no resolved callers (an unknown decorator may register it) | has no resolved callers (may override a method of an unloaded base class) | has no resolved callers (dynamic attribute access may reach it) | has no resolved callers (matches a computed attribute lookup) | is exported without a detected use | has no detected use outside its declaration (public name outside the public API) | has no detected use (public method on an instance that may escape) | has no resolved callers (name appears in a config file) | has no resolved callers (named with its module in a config file) | has no resolved callers (name appears only in tests) | is referenced as a value in reachable code | inherits evidence of use from another symbol | may be unused in production (resolved test caller excluded) | may be reachable through a native callback]`
- Severity: warning
- Default: with `--preview`
- [Preview](../ISSUES.md#f3-functions-and-classes-used-as-values-are-not-references). Inferred entry points, callbacks and dynamic imports can obscure live code.
- Cost: O(V+E)
- Confidence: 100 minus how live the definition looks. 100 when nothing reaches it; 50 when reached only through a `possible` call (e.g. the unique-method fallback); 40 when it carries an unknown decorator that may register it; 50 for a method of a class with a base that is not loaded (it may override a framework method); 70 for open namespace access or a matching computed attribute on a module or class. Known prefixes and suffixes restrict matches to plausible receivers, including inherited methods. In application mode 30 when listed in `__all__` or re-exported. In library mode a public name omitted from a public module's `__all__` scores 70 because explicit imports still work. A public name in a private module scores 80. A public method outside the API scores 50 because callers may obtain instances. With `analysis.name-fallback`, 10 when the name occurs in its own file or in a file that imports it or its module, 50 when it occurs anywhere else (attribute, identifier, string). If a name is both called and passed as a value, the value reference carries the confidence of the scope that reads it, with a minimum score of 10. Recursion alone does not establish use. Every first-party `.py` file counts by default. A resolved certain or likely call from a reachable test keeps the definition live. A name mentioned only in tests scores 10 or 50 with the reason `used-only-in-tests`. Use `--production-only` to disregard test evidence. Callees inherit the confidence of their callers. With a coverage report (`analysis.coverage`, `--coverage`), code that ran is never reported (nor what it calls), and the doubt of code that never ran is divided by 3 (50 becomes 84, 80 becomes 94; reason `never-executed`). `check` reports findings at or above `min-confidence` (default 80).
- Fix hint (`--llm`, JSON `fix`): `verify callers of <symbol> before removing it, or declare how it is used ([entrypoints], a preset, __all__)`

The function is not reachable from any root: nothing live calls it, references it, re-exports it or registers it (decorator entry points, presets).

Fix: check for external callers, then remove it or declare how it is used (`[entrypoints]`, a preset, `__all__`).

Suppress on a line with `# pymapper: ignore[PM401]`.

### PM402 unused-class

Class with no detected live use.

- Message: `class <symbol> [has no detected use | is referenced only from potentially unused code | is only used by code that may be unused | has no resolved callers (name appears elsewhere) | has no resolved callers (name appears in its own file) | has no resolved callers (name appears in a file that imports it) | has only possible callers | has no resolved callers (an unknown decorator may register it) | has no resolved callers (may override a method of an unloaded base class) | has no resolved callers (dynamic attribute access may reach it) | has no resolved callers (matches a computed attribute lookup) | is exported without a detected use | has no detected use outside its declaration (public name outside the public API) | has no detected use (public method on an instance that may escape) | has no resolved callers (name appears in a config file) | has no resolved callers (named with its module in a config file) | has no resolved callers (name appears only in tests) | is referenced as a value in reachable code | inherits evidence of use from another symbol | may be unused in production (resolved test caller excluded) | may be reachable through a native callback]`
- Severity: warning
- Default: with `--preview`
- [Preview](../ISSUES.md#f3-functions-and-classes-used-as-values-are-not-references). Inferred entry points, callbacks and dynamic imports can obscure live code.
- Cost: O(V+E)
- Confidence: 100 minus how live the definition looks. 100 when nothing reaches it; 50 when reached only through a `possible` call (e.g. the unique-method fallback); 40 when it carries an unknown decorator that may register it; 50 for a method of a class with a base that is not loaded (it may override a framework method); 70 for open namespace access or a matching computed attribute on a module or class. Known prefixes and suffixes restrict matches to plausible receivers, including inherited methods. In application mode 30 when listed in `__all__` or re-exported. In library mode a public name omitted from a public module's `__all__` scores 70 because explicit imports still work. A public name in a private module scores 80. A public method outside the API scores 50 because callers may obtain instances. With `analysis.name-fallback`, 10 when the name occurs in its own file or in a file that imports it or its module, 50 when it occurs anywhere else (attribute, identifier, string). If a name is both called and passed as a value, the value reference carries the confidence of the scope that reads it, with a minimum score of 10. Recursion alone does not establish use. Every first-party `.py` file counts by default. A resolved certain or likely call from a reachable test keeps the definition live. A name mentioned only in tests scores 10 or 50 with the reason `used-only-in-tests`. Use `--production-only` to disregard test evidence. Callees inherit the confidence of their callers. With a coverage report (`analysis.coverage`, `--coverage`), code that ran is never reported (nor what it calls), and the doubt of code that never ran is divided by 3 (50 becomes 84, 80 becomes 94; reason `never-executed`). `check` reports findings at or above `min-confidence` (default 80).
- Fix hint (`--llm`, JSON `fix`): `verify callers of <symbol> before removing it, or declare how it is used ([entrypoints], a preset, __all__)`

No live code instantiates, subclasses or references the class, and no entry-point rule (base class, decorator, name) marks it as used. While PM402 is enabled, its methods are not reported separately unless they look less live than the class (higher confidence); suppressing the class finding (inline or `per-file-ignores`) hides them too.

Fix: check for external callers, then remove it or declare how it is used (`[entrypoints]`, a preset, `__all__`).

Suppress on a line with `# pymapper: ignore[PM402]`.

### PM403 unused-method

Method of a live class with no detected live call.

- Message: `method <symbol> [has no detected use | is referenced only from potentially unused code | is only used by code that may be unused | has no resolved callers (name appears elsewhere) | has no resolved callers (name appears in its own file) | has no resolved callers (name appears in a file that imports it) | has only possible callers | has no resolved callers (an unknown decorator may register it) | has no resolved callers (may override a method of an unloaded base class) | has no resolved callers (dynamic attribute access may reach it) | has no resolved callers (matches a computed attribute lookup) | is exported without a detected use | has no detected use outside its declaration (public name outside the public API) | has no detected use (public method on an instance that may escape) | has no resolved callers (name appears in a config file) | has no resolved callers (named with its module in a config file) | has no resolved callers (name appears only in tests) | is referenced as a value in reachable code | inherits evidence of use from another symbol | may be unused in production (resolved test caller excluded) | may be reachable through a native callback]`
- Severity: warning
- Default: with `--preview`
- [Preview](../ISSUES.md#f3-functions-and-classes-used-as-values-are-not-references). Inferred entry points, callbacks and dynamic imports can obscure live code.
- Cost: O(V+E)
- Confidence: 100 minus how live the definition looks. 100 when nothing reaches it; 50 when reached only through a `possible` call (e.g. the unique-method fallback); 40 when it carries an unknown decorator that may register it; 50 for a method of a class with a base that is not loaded (it may override a framework method); 70 for open namespace access or a matching computed attribute on a module or class. Known prefixes and suffixes restrict matches to plausible receivers, including inherited methods. In application mode 30 when listed in `__all__` or re-exported. In library mode a public name omitted from a public module's `__all__` scores 70 because explicit imports still work. A public name in a private module scores 80. A public method outside the API scores 50 because callers may obtain instances. With `analysis.name-fallback`, 10 when the name occurs in its own file or in a file that imports it or its module, 50 when it occurs anywhere else (attribute, identifier, string). If a name is both called and passed as a value, the value reference carries the confidence of the scope that reads it, with a minimum score of 10. Recursion alone does not establish use. Every first-party `.py` file counts by default. A resolved certain or likely call from a reachable test keeps the definition live. A name mentioned only in tests scores 10 or 50 with the reason `used-only-in-tests`. Use `--production-only` to disregard test evidence. Callees inherit the confidence of their callers. With a coverage report (`analysis.coverage`, `--coverage`), code that ran is never reported (nor what it calls), and the doubt of code that never ran is divided by 3 (50 becomes 84, 80 becomes 94; reason `never-executed`). `check` reports findings at or above `min-confidence` (default 80).
- Fix hint (`--llm`, JSON `fix`): `verify dispatch and framework hooks before removing <symbol>, or declare how it is used`

The class is live but this method is never called through the class, its instances, `self` / `cls` / `super()`, or as an override of a live method in a base class. Dunder and protocol methods are always live.

Fix: check for external callers, then remove it or declare how it is used.

Suppress on a line with `# pymapper: ignore[PM403]`.

### PM404 unused-module

First-party module that nothing imports and that is not an entry point.

- Message: `module <symbol> [has no detected importers | is imported only by potentially unused modules | is only imported by modules that may be unused | is not imported (name appears elsewhere) | is only reached through possible calls | is not imported (may be run as a script) | is not imported (name appears in a config file) | is not imported (name appears only in tests) | may be unused in production (test importer excluded) | may be imported by native code]`
- Severity: warning
- Default: with `--preview`
- [Preview](../ISSUES.md#f3-functions-and-classes-used-as-values-are-not-references). Inferred entry points, callbacks and dynamic imports can obscure live code.
- Cost: O(V+E)
- Confidence: 100 when no live module imports it or calls into it; 50 when reached only through `possible` calls or when its name occurs in another file (for instance `importlib.import_module("pkg.plugins.x")`; `used-only-in-tests` when only test code names it); 40 for a module outside any regular package (it may be run as a script) and for modules imported only from such modules. With a coverage report, a module that was imported is never reported and the doubt of one that never was is divided by 3 (40 becomes 80; reason `never-executed`). Use `--production-only` to disregard test importers.
- Fix hint (`--llm`, JSON `fix`): `check dynamic and external imports before removing module <symbol>, or declare it as an entry point`

No first-party module imports it, it is not a script or `__main__` module, not an entry point, and (in library mode) not part of the public package. Test modules are usually entry points via the `pytest` preset. Packages (`__init__.py`) are never reported. While PM404 is enabled, the module's defs and imports are reported only when they look less live than the module (higher confidence); suppressing the module finding (`ignore[PM404]` on line 1 or `per-file-ignores`) hides them too.

Fix: delete the module, or declare it as an entry point.

Suppress on a line with `# pymapper: ignore[PM404]`.

### PM405 unused-import

Import that neither its module nor any importer of that module uses.

- Message: `import <name> has no detected use`
- Severity: warning
- Default: with `--preview`
- [Preview](../ISSUES.md#f5-dynamic-loading-patterns-are-not-recognised). Dynamic access and annotation references can hide import usage.
- Cost: O(V+E)
- Confidence: 100 when no module uses the name, minus: 30 when the importing module uses dynamic access (`globals()`, `vars()`, `getattr`, `__getattr__`), 30 for public imports when the module's computed `__all__` is uncertain (`dynamic-exports`), 40 when another module star-imports it (public names), 40 when another file mentions both the name and the module without importing it (string references such as `mock.patch("pkg.mod.name")`), 30 for an application-mode `__init__.py` re-export, 20 in an `__init__.py` (20 more for a submodule import, often made for its side effects), 50 under `if TYPE_CHECKING:`, 10 for another conditional import.
- Fix hint (`--llm`, JSON `fix`): `delete the import of <name>, or add <name> to __all__ if it is part of the module's API`

Unlike per-file linters, this also follows re-exports: an import counts as used when another module imports the name from here or accesses it as `module.name`. A shadowing parameter or simple reassignment, an unrelated attribute, a docstring or printed string does not count as a read. Quoted annotations and literal lookups can still supply evidence. Imports listed in `__all__` (including public names selected from `dir()`), the `import x as x` idiom, `__init__.py` re-exports in library mode, star imports, `__future__` imports and `try`/`except ImportError` fallbacks are kept. `--production-only` excludes test files as consumers. PM405 skips text snippets in `test-examples/` unless you request them directly. Scripts with a main guard, module-level call, shebang or executable permissions are still checked.

Fix: delete the import, or add the name to `__all__` if it is part of the module's API.

Suppress on a line with `# pymapper: ignore[PM405]`.

### PM406 unused-constant

Module constant with no detected use.

- Message: `constant <name> [has no detected use | may be part of a public library API | is omitted from __all__ but may be imported directly | may be accessed dynamically | may be used through a wildcard import | is named in configuration | is referenced only by tests | has no detected production use (test reference excluded)]`
- Severity: warning
- Default: off
- [Preview](../ISSUES.md#f25-module-constants-have-no-unused-rule). Module constants may be read externally or through dynamic configuration.
- Cost: O(V+E)
- Confidence: 100 without a detected use in application mode. Public library names score 30, or 70 when omitted from a static __all__. Possible dynamic access, wildcard imports, bare configuration references and test-only references cap confidence at 50.
- Fix hint (`--llm`, JSON `fix`): `check external and dynamic uses of <name> before changing the declaration`

Select PM406 to check uppercase module names assigned one scalar literal. Simple annotations with an initializer are supported. Rebindings, conditional assignments, unpacking, calls, computed initializers and annotations without a value are skipped. Explicit exports, lexical reads, direct imports and resolved module attributes count as uses. External callers, dynamic lookups and configuration can still escape detection.

Fix: check external and dynamic consumers before changing the declaration.

Suppress on a line with `# pymapper: ignore[PM406]`.


## Duplication

### PM501 duplicate-code

Block of code with a similar token sequence elsewhere.

- Message: `<int> code lines similar to <file>:<int>`
- Severity: info
- Default: off
- [Preview](../ISSUES.md#f9-output-metric-and-query-defects). Docstrings can inflate clone sizes and both copies can be reported.
- Cost: expensive
- Threshold: `thresholds.dupes-min-tokens` (parameter; default 50)
- Threshold: `thresholds.dupes-min-lines` (parameter; default 6)
- Confidence: Estimated token similarity. Names and literals are normalised for matching. The score compares short token hashes, so even 100 cannot establish equal source or behaviour.
- Fix hint (`--llm`, JSON `fix`): `compare both blocks before extracting shared logic`

A match requires at least `dupes-min-tokens` normalised tokens and `dupes-min-lines` code lines in each copy. Count a line if a retained token starts on it. Blank lines, comments, import statements, standalone strings such as docstrings and overload signatures do not count. Stub files are skipped. Source ranges still include intervening lines.

Each copy gets one finding pointing to its best match. A pair groups the visible findings for two matching ranges, regardless of direction. Three copies can give three findings and two pairs. Filtering, suppressions and baselines apply to individual findings. JSON preserves both ranges and their `code_lines` counts. The PM501 summary gives `count` for findings and `pairs` for the distinct reported pairs.

Fix: compare both blocks before extracting shared logic into a function or base class.

Use `pymapper check --select duplicates` to enable token-window hashing across first-party files.

Suppress on a line with `# pymapper: ignore[PM501]`.


## Dependencies

### PM601 undeclared-dependency

Import of a third-party distribution not declared in `pyproject.toml`.

- Message: `<name> is provided by <name>, which is not a declared dependency`
- Severity: error
- Default: on
- Cost: O(n)
- Confidence: 100 when the import name maps to a distribution through installed dist-info metadata (`top_level.txt`, `RECORD`), 90 through the built-in table of import names that differ from their distribution (`yaml` -> `PyYAML`), 60 for a guess from the name alone (below the default gate). An import with an `ImportError` fallback gets at most 50. A handler that directly raises keeps the original confidence.
- Fix hint (`--llm`, JSON `fix`): `add <name> (it provides <name>) to the project's dependencies`

First-party code imports a module whose distribution is not listed in `[project.dependencies]`, `[project.optional-dependencies]`, a `[dependency-groups]` group or the poetry / uv / pdm dependency tables of the `pyproject.toml` that applies to the file (its nearest project unit that declares dependencies). The code works only because the package happens to be installed. What a declared meta-package (installed, no importable name) requires directly counts as declared, and so do the development groups of a uv workspace root for the test code of its members. Units whose `dependencies` are `dynamic` are not checked (unless Poetry lists them in `[tool.poetry.dependencies]`). Reported once per import statement and distribution, at the module (`from yaml import (a, b)` reports `yaml` once, on the statement's first line).

Fix: add the distribution to the project's dependencies.

Suppress on a line with `# pymapper: ignore[PM601]`.

### PM602 unused-dependency

Declared dependency with no detected import or runtime use.

- Message: `dependency <name> is declared but never imported`
- Severity: warning
- Default: with `--preview`
- [Preview](../ISSUES.md#f10-deps-defects). Runtime plugins and command-line tools can appear unused.
- Cost: O(n)
- Confidence: 100 when the import name maps to a distribution through installed dist-info metadata (`top_level.txt`, `RECORD`), 90 through the built-in table of import names that differ from their distribution (`yaml` -> `PyYAML`), 60 for a guess from the name alone (below the default gate). An import with an `ImportError` fallback gets at most 50. A handler that directly raises keeps the original confidence.
- Fix hint (`--llm`, JSON `fix`): `check runtime use of <name> before removing it or moving it to another group`

A distribution in `[project.dependencies]` (or poetry's main dependencies) provides no module that the unit's first-party code imports. Optional and development groups are not checked. Literal commands in Makefiles, Dockerfiles, Compose files and Procfiles, plus project entry points, can show runtime use. Installed plugin registrations and distributions without importable names lower confidence to 50. Declare external runtime use in `analysis.runtime-dependencies`.

Fix: check runtime use before removing a dependency or moving it to another group.

Suppress on a line with `# pymapper: ignore[PM602]`.

### PM603 private-import

Import of a private module or name of a third-party package.

- Message: `<name> is private to <name>`
- Severity: warning
- Default: on
- Cost: O(n)
- Confidence: always 100
- Fix hint (`--llm`, JSON `fix`): `use the public API of <name> instead of <name>, or pin the version and isolate the access in one module`

The import path contains a component starting with an underscore (`pkg._internal`, `from pkg import _helper`) of a third-party distribution; dunders (`__version__`) and the lone `_` (the gettext idiom) are not private. A private module is reported once per import statement, at the module; a private name at the name. Private internals change without notice between releases.

Fix: use the package's public API, or pin the version and isolate the access in one module.

Suppress on a line with `# pymapper: ignore[PM603]`.

### PM604 transitive-dependency

Import of a distribution installed only as a dependency of a dependency.

- Message: `<name> is provided by <name>, installed only as a dependency of <name>`
- Severity: warning
- Default: off
- [Preview](../ISSUES.md#f10-deps-defects). Transitive dependencies through extras need further validation.
- Cost: O(n)
- Confidence: 100 when the import name maps to a distribution through installed dist-info metadata (`top_level.txt`, `RECORD`), 90 through the built-in table of import names that differ from their distribution (`yaml` -> `PyYAML`), 60 for a guess from the name alone (below the default gate). An import with an `ImportError` fallback gets at most 50. A handler that directly raises keeps the original confidence.
- Fix hint (`--llm`, JSON `fix`): `declare <name> (it provides <name>) directly; it is installed only as a dependency of <name>`

A refinement of PM601: the imported distribution is not declared, but a declared dependency requires it, directly or transitively (installed `Requires-Dist` metadata, extras honoured). It may disappear when that dependency changes. When this rule is enabled such imports are reported as PM604 instead of PM601; it is off by default because PM601 already reports them.

Fix: declare the distribution directly.

Suppress on a line with `# pymapper: ignore[PM604]`.


## Dead-code evidence

Confidence measures static evidence. Even a score of 100 can miss a runtime use.

| Reason | Evidence |
|---|---|
| `no-references` | no reference found in the analysed inputs |
| `only-used-by-unused-code` | known references come from code that may itself be unused |
| `name-in-same-file` | its name occurs elsewhere in its own file (not as a resolved call) |
| `name-in-importer` | its name occurs in a file that imports it or its module |
| `name-elsewhere` | its name occurs in some other file (attribute, identifier, string, config) |
| `possible-call-only` | only speculative call targets link to this definition |
| `module-dynamic-access` | its module namespace or receiver is accessed dynamically |
| `dynamic-base` | a loaded base class performs name-based dispatch |
| `getattr-prefix` | its name starts with the constant prefix of a dynamic getattr |
| `unknown-decorator` | it carries a decorator that may register it |
| `external-base` | a method of a class whose base is not loaded (may override a framework method) |
| `exported` | listed in __all__ or re-exported |
| `library-public-not-in-all` | a public name outside the wildcard exports or in a private module (library mode) |
| `library-api-method` | a public method of a class outside the public API (library mode) |
| `config-reference` | named in a config file (YAML, TOML, JSON, ...) |
| `string-reference` | its dotted path occurs in a string literal |
| `script-like` | a module outside any regular package (may be run as a script) |
| `star-imported` | another module star-imports this file |
| `init-reexport` | an __init__.py re-export (application mode) |
| `package-init` | in an __init__.py |
| `init-submodule` | a submodule import in an __init__.py (often for side effects) |
| `type-checking-import` | under `if TYPE_CHECKING:` |
| `conditional-import` | a conditional import |
| `external-override` | overrides a method of a third-party or stdlib base class |
| `used-only-in-tests` | only test code provides weak name evidence |
| `never-executed` | the coverage report lists its code as unexecuted |
| `value-reference` | reachable code also reads the name as a value (for example a callback) |
| `dynamic-exports` | the module computes __all__ and may export this import |
| `getattr-suffix` | its name ends with the constant suffix of a dynamic getattr |
| `test-caller` | a test calls it through a certain or likely edge excluded from production review |
| `test-importer` | a test imports this module, excluded from production review |
| `native-callback` | native code may reach the module or symbol without a Python call site |
