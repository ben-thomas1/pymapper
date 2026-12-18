# What a Pymapper result establishes

Pymapper builds a static model of the saved project. Its confidence scores describe
the evidence available to a rule. **A score of 100 does not guarantee that deleting
code is safe.** For a concrete review procedure, see [Verifying a finding](review.md).

## Scope and incomplete input

- Check `--stats`, `--show-files` and `--show-settings` when a result looks surprising.
  A named path can add an ignored file or expand the set of inputs. This can change
  the graph even for a finding in a different file. Separate project roots need
  separate invocations. [Input selection](cli.md#inputs-and-report-scope) describes
  how to choose the working directory.
- The parser recovers after errors. Diagnostics from recovered code can be useful
  while other definitions or imports are missing. Inspect warnings or JSON
  `summary.incomplete`. An explicitly empty selection is an error. A partial check
  can still return 0 when no finding meets the threshold. Baseline updates reject
  incomplete input.
- Finding IDs distinguish repeated occurrences in output order. Adding or removing
  occurrences, changing enabled rules or changing a baseline key can change an ID.
  Reproduce an ID with the same source revision, options and environment.

## Call resolution

The graph distinguishes calls, possible targets, override dispatch, value reads
and importers. A method can override another method without ever being invoked.
`analyze callers SYMBOL --edges likely --no-overrides` narrows the result to
resolved call paths. `analyze impact SYMBOL` also shows direct reads and importers.

The resolver follows common constructors, annotations and assignments.
Nested branches, multiple assignments in one arm, loops and exception
handling can retain earlier receivers or lose alternatives. It bounds
receiver alternatives at eight and structural protocol matching at
32 required names and 64 candidate classes. A matching method name cannot
establish signature compatibility. Calls through monkey-patching, metaclasses,
arbitrary factories or a chain of containers can be absent. Those gaps affect
PM204 and caller rankings as well. [Query semantics](cli.md#query-subcommands)
describe what each count includes.

## Imports and architecture

PM301 reports connectivity. Read the witness and its timing before diagnosing a
startup problem. A function-local import, an explicit lazy import or a type-only
path may never run during initialization. An eager cycle can exist elsewhere in
the same component as a requested module. A single witness cannot display every
cycle in a component.

Contracts operate on the selected import graph. They cannot prove which runtime
branch supplies a module or whether an absent top-level name should have been a
local package. Check unresolved imports, source roots, exclusions and the full
witness path before changing an architecture rule. Environment-specific import
hooks and implicit runtime lazy-import switches can change the actual graph.

## Dead code

External consumers, side-effect imports and runtime registrations can keep a
candidate live. Verify package exports, scripts, decorators, migrations and
framework conventions. A library may ship a CLI. Review the mode shown by
`check --select PM4 --stats` and set [unit overrides](cli.md#choosing-the-mode-of-a-workspace-member)
when the inferred role is wrong. Automatic framework recognition needs a
declaration and matching Python evidence. A wrapper around a framework factory
may require an explicit preset or entry point.

An installed wheel can contain test helpers and private modules whose consumers
are absent. Public names in private modules can still score 80. In particular,
a large number of PM401 or PM402 reports on a wheel may reflect the files it
omits. Check the source distribution and downstream tests. A class defined
only to trigger a metaclass or `__init_subclass__` can also have no visible
read. Keep a test for the side effect before considering removal.

For an external protocol that calls a method by name, set an exact member
entry such as `--config 'entrypoints.members = ["_sympy_"]'` after verifying
the convention. This applies to every matching member in the analysis.
Use a qualified entry point when only one class should be covered.

Name fallback is deliberately conservative. For example, an independently stored
`key = "run"` can supply weak evidence for another function of the same name.
A direct `vars(handlers)["run"]` lookup has a known owner. A spelling in another
file, a returned label or a complex comprehension can still influence name
matching. A returned label alone cannot establish an import read. Quoted
annotations are limited to short expressions (200 bytes, 16 bracket levels)
and common containers for nested strings. A complex annotation can lose a
reference. Compare evidence lines with the actual binding. Configuration
matching uses hashes, so a match is a lead to inspect.

A method can delegate attribute lookup to a helper. The analysis follows one
resolved call with a recognizable receiver and key, including simple positional
arguments. It limits stored hints and inspects up to eight positional key
arguments. Keyword forwarding, arbitrary formatting, reassignments in complex
branches and multi-step delegation can miss a use or credit the wrong handler.

For two methods with the same name, a direct `self` or `cls` access can
identify the owner. The check keeps the broader fallback when inheritance,
re-exports, receiver reassignment or several callers make that ambiguous.
It also limits the number of declarations and importing modules it inspects.
An unreferenced method can still score below the reporting threshold.

`--production-only` separates test consumers from production use. Coverage from
a test run can still mark production code as executed. A report with out-of-range
lines is ignored for the affected file. Line numbers alone cannot detect every
edit that makes a coverage report stale. Regenerate it from the same checkout.

## Executable text fixtures

A Python file can serve as both a script and the expected text of a generated
program. Pymapper keeps executable-looking files in `test-examples/` eligible
for PM405. It cannot reliably decide whether a test opens them for comparison
or intends to run them. Where the project owns that decision, use an exact
[per-file ignore](cli.md#suppressions-per-file-ignores-baselines). For example,
this setting applies only to the generated rule cases in the SymPy snapshot.

```toml
[rules.per-file-ignores]
"sympy/parsing/autolev/test-examples/ruletest*.py" = ["PM405"]
```

This also hides future PM405 findings in matching files, even when you name
one directly. Use a line suppression if just one import is intentional.

## Dynamic imports

- Literal absolute loads and simple lazy re-exports contribute to the graph.
  A substituted loader or a different runtime branch may change the target.
  Computed names, relative dynamic imports, complex getters and independently
  saved expressions can remain unresolved.
- Import evidence from `exec` is limited to short static code, up to 4 KiB.
  For a generated f-string it uses complete statements before interpolation.
  Arbitrary string construction, escapes and nested execution can lose imports.
- A directory scan needs a recognized enumerator and a loader consuming the
  iteration variable. The analysis does not enumerate arbitrary runtime paths.
  Declare custom [plugin directories](cli.md#plugin-discovery) or name precise
  entry points. Scanning a directory does not establish that every helper runs.
- Notebook analysis follows saved Python cells in document order. Different
  execution order, incomplete syntax across cells, magic commands and external
  kernels can change behaviour. See [cell positions and input limits](cli.md#jupyter-notebooks).
- Native consumers can be invisible from Python. [Native evidence](cli.md#native-callers)
  supports known callbacks, common literal C API operations, Cython and stub imports,
  and selected strings in compiled files. Symbol strings in binaries can coincide.
  These are possible uses. Complex C or C++ expressions and indirect calls remain
  outside the model. Use a runtime trace for a definitive call path.

## Module constants

PM406 covers [single uppercase scalar assignments](cli.md#reviewing-module-constants).
It skips rebindings and side-effectful or computed initializers. Dynamic exports,
public API, reflection, aliases and conditional reassignment can make a name
externally visible. An intentionally declarative table can look unused. Inspect
`explain module:NAME` and downstream consumers before editing it.

## Duplicate code

PM501 estimates similarity after token normalization. It may match code with
different names, constants, indentation or effects. Even 100 is a similarity
score. Inspect both ranges. Comparable code lines can be fewer than physical lines
because imports, comments, blank lines and standalone strings can be skipped.
A cluster reports a partner for each copy, so a three-copy group can show two
distinct pairs. Suppressions, path filters and baselines can leave only one
visible diagnostic of a pair.

## Dependencies

The mapping from import name to distribution depends on the selected installation.
A dependency used by another service, a provisioner or a plugin loader may have
no Python import. PM602 checks common literal invocations. Complex shell scripts,
YAML expansion, uninstalled plugins and generated container paths can still
hide usage. Declare intentional [runtime dependencies](deps.md).

PM604 follows installed dependency metadata with the requested extras. Missing
metadata, unsupported markers or a target platform different from the host can
leave a transitive relationship unproved. Check the active dependency group and
the lockfile before moving or removing a declaration.

## Live checks and cached results

The CLI watcher and [editor server](cli.md#editor-diagnostics) use saved files.
The server relies on client notifications. It publishes diagnostics for ordinary
source files and manifests. Notebook cells contribute evidence without receiving
virtual editor diagnostics. PM501 requires a batch check. Restart after a package
installation, interpreter change or change to the worker count.

Use `-n` for an independent check. First-party files use file identity, timestamps
and content checks. Installed source is trusted against the distribution's RECORD
or the interpreter installation. An in-place edit to an installed source file
without a corresponding metadata change can evade that validation.

## Measuring performance

The default check skips call and liveness extraction. Full analysis keeps more
information and has a different memory and throughput budget. The historical
full-extraction targets of 400 MB/s per core and 15 bytes per line remain
unmet on the mixed standard-library corpus. See the [measurements](benchmarks.md)
for the actual scopes, hardware and comparison.
