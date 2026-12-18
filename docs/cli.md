# Pymapper command reference

Run `pymapper -h` for a summary, `pymapper check --help` for all check options,
or `pymapper help analyze callers` for help with a nested command. The
[guided tour](usage.md) uses the bundled demo project.

| Command | Result |
|---|---|
| `pymapper check [PATH]...` | Diagnostics from selected rules |
| `pymapper server` | [Saved-file diagnostics for editors](#editor-diagnostics) over standard input and output |
| `pymapper rule PM401`, `pymapper rule unused-function` | What a rule checks and its limitations |
| `pymapper rule --all` | All rules with their names, groups and stability |
| `pymapper explain TARGET [PATH]...` | Evidence for a specific finding or symbol |
| `pymapper analyze [PATH]...` | Project summary |
| `pymapper analyze COMMAND` | [Queries](#query-subcommands) about calls, imports or dependencies |
| `pymapper config [OPTION]` | Available settings, or help for a key such as `thresholds.max-mccabe` |
| `pymapper config --template` | Commented TOML with defaults and cost notes |
| `pymapper version`, `pymapper -V` | Installed version |

## Upgrading from 0.4

| Earlier command or option | Use in 0.5 |
|---|---|
| `pymapper callers NAME`, `pymapper summary`, etc. | `pymapper analyze callers NAME`, `pymapper analyze` |
| `pymapper path A B --root DIR` | `pymapper -C DIR analyze path A B` |
| `pymapper deps --score` | `pymapper analyze deps --score` |
| `pymapper deps --check` | `pymapper check --select dependencies` |
| `pymapper check --deps --stdlib` | `pymapper check --include-deps --include-stdlib` |
| `pymapper check --select PM501 --set 'analysis.dupes = true'` | `pymapper check --select duplicates` |
| `pymapper config` to inspect a project | `pymapper check --show-settings` |
| `--set 'KEY = VALUE'` | `--config 'KEY = VALUE'` |
| `--exclude GLOB` to add a pattern | `--extend-exclude GLOB` |
| `--save-baseline FILE` | `--baseline FILE --update-baseline` |

The new default set omits preview rules and includes stable dependency checks.
Use `--preview` for the default preview checks or explicitly select the rules
you want. Compare `--statistics` before updating an existing CI baseline.

## Global options

| Flag | Effect |
|---|---|
| `-C DIR, --directory DIR` | Change working directory before resolving CLI paths. Repeat to descend further. |
| `--config FILE` | Use one TOML file instead of discovering one. |
| `--config 'KEY = VALUE'` | Override a setting. Repeat for additional TOML fragments. |
| `--isolated` | Ignore configuration files. Inline TOML overrides still work. |
| `--color auto\|always\|never` | Control human report colours. Auto honours a nonempty `NO_COLOR`. |
| `-v, --verbose` | Include diagnostic detail and phase timings. |
| `-q, --quiet` | Omit warnings and the ordinary text report footer. |
| `-s, --silent` | Silence console output while preserving the exit status. |

`-C a -C b` behaves like changing into `a/b` before running the command. The
project root may be an ancestor of that directory. Text paths are relative
to the resulting working directory. JSON and SARIF paths are project-relative.

## Project root

Discovery starts at the first path's directory or the working directory.
Pymapper walks upwards and uses the nearest configuration. Within one directory
`pymapper.toml` takes precedence over `[tool.pymapper]` in `pyproject.toml`.
Use `--config FILE` for a different filename.

A discovered configuration file's directory becomes the root. `--config FILE`
replaces the settings and keeps the project rooted at the target. Relative paths
inside that settings file resolve against the target project root. For example,
`pymapper -C app check --config ../common.toml` checks `app` using the shared
settings. Without a discovered config Pymapper prefers the outermost uv workspace, the
nearest Git checkout, the outermost project file, then the starting directory.
This fallback respects the Git boundary and avoids choosing the user's home
or its ancestors from below it. Nested projects supply their own import roots
and dead-code modes. Inspect the result with `check --show-settings`.

Built-in defaults are applied first, then the configuration file, inline
overrides in order, and finally typed options. Relative paths in files use
the project root. Relative paths on the CLI use the working directory.
Globs use the project root.

### Inputs and report scope

The analyser loads the configured `paths` (by default the project root).
Positional paths restrict the reported locations. If a positional path
inside the root lies outside the configured inputs, Pymapper also loads it,
which can change results. For example, `check .` at the root can analyse
more than `check` with `paths = ["src"]`. Pymapper warns when the graph expands. To keep the
same graph, omit positional paths and filter the JSON findings by `path`.
Use `--show-files` to see the actual inputs.

`check` uses a single graph rooted at the first target. A parent project
can include multiple units. Check independent projects in separate commands.
A target outside that root or an explicit selection with no readable Python
files exits 2. PM602 can also target a manifest of an analysed unit. A
partially skipped selection warns and cannot replace a baseline.

A file or directory explicitly named on the command line overrides
`.gitignore`, `.ignore` and `.git/info/exclude` for that entry. For example,
if Git ignores `generated/`, `pymapper check generated/a.py` includes that
file without loading its ignored siblings. `pymapper check generated` enters
the directory and applies normal ignore rules to the contents. `check .`
continues to skip `generated/`. Explicit Pymapper exclusions still apply.
The same rule applies to analysis queries, file listing and watch updates.

| Option | Effect |
|---|---|
| `--exclude GLOB` | Replace the default or configured exclusion list. Repeat for multiple patterns. |
| `--extend-exclude GLOB` | Add a pattern, keeping existing exclusions. Repeatable. |
| `--respect-gitignore`, `--no-respect-gitignore` | Enable (default) or disable ignore-file processing. |
| `--venv DIR` | Pick a virtual environment instead of automatic discovery. |
| `--include-deps`, `--no-deps` | Load installed third-party source or disable it. |
| `--include-stdlib`, `--no-stdlib` | Load standard library source or disable it. |
| `-n, --no-cache` | Disable cache reads and writes. |
| `--cache-dir DIR` | Override the project-local `.pymapper_cache`. The last value wins. |
| `-j N, --threads N` | Bound the worker pool. Zero uses one worker per logical CPU. |

Dependency checks can use installed metadata without parsing third-party
sources. Loading dependencies or the standard library also makes their
definitions available for resolution and queries.

With caching enabled, Pymapper reuses parsed distribution names and
file ownership from installed `.dist-info` directories. It checks directory
membership, file identity, size and modification and change times on each
load. It reads legacy, editable, direct URL or incomplete metadata directly.
A damaged snapshot triggers fresh discovery. `--stats` reports
`distribution_cache_hits` when an environment is present. Use `-n` to
compare with a completely uncached run.

## Rule selection

| Command | Checks |
|---|---|
| `pymapper check` | Default-enabled stable rules |
| `pymapper check --all` | All stable rules |
| `pymapper check --preview` | Default stable and default preview rules |
| `pymapper check --all --preview` | All rules, including expensive duplicate detection |
| `pymapper check --select cycles --select deadcode` | Import cycles and unused definitions/modules |
| `pymapper check --extend-select duplicates` | Add duplicate detection to the selected or default set |
| `pymapper check --all --ignore complexity` | Stable rules except complexity checks |

`--select` replaces the base rule set. `--extend-select` adds rules.
`--ignore` disables them. Each accepts repeated arguments or comma-separated
lists. `--all` is shorthand for `--select ALL`. Use `--no-preview` to override
`preview = true` in a file. The [rule reference](rules.md) documents the costs,
thresholds and limitations of every rule.

| Group | Codes | Group | Codes |
|---|---|---|---|
| `complexity` | PM101–107 | `deadcode` | PM401–404, PM406 |
| `coupling` | PM201–204 | `imports` | PM405 |
| `cycles` | PM301 | `duplicates` | PM501 |
| `contracts` | PM302–304 | `dependencies` | PM601–604 |

Individual names (`unused-function`), codes (`PM401`), and prefixes (`PM4`)
also work. A specific selection opts into matching preview rules and warns if
preview mode is off. Broad selectors `ALL` and `PM` respect preview mode.
More specific selectors win. Groups count as one-digit prefixes and ties go
to `ignore`. Contract checks need `[[contracts]]` entries. Use `pymapper rule
--all --output-format json` to inspect the registry programmatically.

### Confidence and dead code

`--confidence N` sets the minimum reportable score (0–100, default 80).
A score measures the available evidence. Even a 100 can miss a runtime
reference through a callback, reordered notebook cells, plugin or native extension.

- `--mode library` treats public APIs as roots. `--mode application` follows
  entry points. `--mode auto` decides per project unit. Inspect its decision
  and ignored guards with `check --select deadcode --stats`.
- Dead-code checks infer `pytest`, `fastapi`, `flask`, `django`, `click` and
  `pydantic` conventions per project unit. Use `--stats` to see the inferred
  presets and `[entrypoints]` for project-specific callbacks.
- `--coverage FILE` reads coverage.py JSON when dead-code checks run.
  Executed functions count as live. Missing execution can raise the score
  of weakly referenced code. Entries containing out-of-range executed, missing
  or excluded lines are ignored with a warning. Other entries still apply.
  `--no-coverage` ignores a configured report.

### Framework callbacks

Automatic presets use the unit's own `pyproject.toml` dependencies, including
optional dependencies and development groups. The code must also supply
evidence of the framework. For example, a unit declaring FastAPI can register
`@router.get("/")` through `router = APIRouter()`, including an imported
router from that unit. An unrelated object's `@cache.get` retains the usual
unknown-decorator score. Production-only review skips automatic pytest
conventions and imports through excluded tests.

Set `auto-presets = false` in `pymapper.toml` to disable inference.
Explicit `presets` and repeatable `--preset` flags still apply across units
and match decorator spellings even when the receiver cannot be resolved.

A qualified configuration value such as `_target_: pkg.start` can select a
function imported or re-exported by `pkg/__init__.py`. Pymapper follows the
module-level binding to its implementation. With PM4 enabled, `explain`
can show the configuration file and line even if no finding remains.

HTTP handler subclasses keep uppercase verb methods such as `do_GET` live
with their class. Pydantic models likewise retain known overrides such as
`model_post_init`. Both checks use the imported base, including aliases and
local re-exports, with or without dependency source. Ordinary helpers remain
eligible for findings. An additional unknown base can still lower their score.

Alembic revisions under `versions/` register their module-level `upgrade`
and `downgrade` hooks when the parent directory contains `env.py` or matches
a literal `script_location`. Pymapper reads that setting from `[alembic]`
in `alembic.ini` or `[tool.alembic]` in `pyproject.toml`. Relative paths and
`%(here)s/` use the configuration file's directory. Detection only applies
to files already included in the project.

### Native callers

Native extensions can call into Python without a Python call site. PM4
recognises specific CPython callbacks for SQLite dumps, ctypes field
layout, object reduction, module display, bootstrap imports and Android
startup. Each needs a matching qualified name, signature and wrapper
import. For example, `sqlite3.Connection.iterdump()` calls
`sqlite3.dump:_iterdump`, and the wrapper must import `_sqlite3`.
The callback and helpers reached only through it score at most 50 before
coverage adjustments. Other modules and unrelated private functions keep
their ordinary scores.

Supply known files with repeated `--native-file FILE` or the TOML list
`analysis.native-files`. Only PM4 reads these inputs. For example, use
`pymapper check --select PM4 --native-file native/bridge.c`. Pymapper reads
up to 64 regular files (16 MiB each, 64 MiB total) and never loads a shared
library. It recognises simple C API import and attribute lookups on the same
handle, absolute Python imports in Cython sources and stubs, and adjacent
NUL-terminated module and attribute names in compiled extensions.

For C and C++, Pymapper follows simple assignments of literal
`PyImport_ImportModule` results to local handles and direct uses of those
handles in `PyObject_GetAttrString` or `PyObject_CallMethod`. It also
recognises `PyImport_ImportModuleAttrString`. Calls may span lines or occur
inside a return expression. The scanner skips comments, quoted examples and
inactive branches of literal `#if 0` and `#if 1` conditions. It does not expand
macros or evaluate general preprocessor expressions. Indirect calls, complex
assignments and conditional builds can therefore lead to missing or extra
evidence. The scan rejects files exceeding 16,384 simultaneous bindings.

These matches supply possible use without adding call edges. An isolated symbol
string cannot activate every definition of that name. Use `explain` to see
the source of a match. For other runtime registrations, declare a specific
entry point or provide coverage.

### Plugin discovery

When Python code iterates over a known directory or a package's `__path__` and
uses the loop variable in a module loader, PM404 treats the scanned files as
possible imports. For example, `pkgutil.iter_modules(p.__path__)` covers direct
children and `pkgutil.walk_packages(p.__path__)` includes subpackages.
Literal `os.listdir`, `glob` and `Path.glob` scans use paths relative to the
project unit. A directory listing alone supplies no evidence.

Scans can be assigned before a loop. For a sibling plugin loader, the
recognised pattern globs `*.py` beside `__file__`, strips the extension
with `basename(path)[:-3]` and passes the resulting names to a relative
`__import__(name, globals(), locals(), [], 1)`. This gives possible use to
sibling modules without exempting nested packages or every definition in
those modules. The scanner examines up to 512 bytes per expression and
retains at most 32 saved scan results per file.

For custom loaders declare the scanned trees explicitly. Paths use the
project root. This marks modules and leaves unused helpers eligible for PM401.

```toml
[entrypoints]
plugin-dirs = ["src/jobs/plugins"]
```

### Dictionary lookups and registration

Literal dictionary keys supply evidence for their own namespace. For
example, `vars(handlers)["run"]` can keep `handlers.run` live while leaving
`other.run` eligible for a finding. If the key is stored separately
(`key = "run"`, then `vars(handlers)[key]`), the assigned string can also
provide weak evidence for other definitions named `run`. A separate
`handlers.run()` call can likewise contribute its attribute spelling.
Use `check --select deadcode --confidence 0` to inspect low scores.

Computed `getattr` keys can restrict possible handlers by prefix, suffix
or both. This includes simple f-strings, concatenation and `%s` templates.
For example, `getattr(self, "load_%s_file" % kind)` can reach `load_csv_file`
without protecting `load_cache` or a method on an unrelated class. A resolved
helper can take the receiver as its first argument. A method can also pass a
simple computed key to a lookup in another method. These matches provide
evidence of possible use and create no synthetic Python calls.

A loop over `vars(module).values()` can provide registration evidence when
it calls the values or tests for subclasses of a loaded base. For decorators
that inspect the caller's locals by function name, the imported binding must
match the decorated name in the same scope. These checks rely on the scanned
Python sources and do not execute decorators or callbacks.

### Python cell scripts

For marimo, dead-code checks recognise `@app.cell` and `@app.cell(...)` on
instances of the imported `marimo.App`. Each cell is independent, even when
several use the name `_`. Function metrics skip those anonymous cell
wrappers. Named functions and helpers inside the cells retain their checks.

In a `.py` file, two or more standalone `# %%` or `#%%` separators and a
module-level call after the second separator identify an interactive script.
The module counts as an entry point. Its unused functions can still receive
PM401 in application mode. These conventions leave automatic mode selection
unchanged.

### Jupyter notebooks

The first-party walk includes `.ipynb` files. Python code cells share one
namespace in document order. Markdown, raw cells, outputs and arbitrary metadata
cannot supply references. Notebook code is never executed. Use
`--extend-exclude '*.ipynb'` to skip notebooks.

```sh
pymapper analyze imports notes.ipynb --direction out --output-format json
pymapper analyze callers chart:plot
```

Use the notebook file name including its extension. As for Python modules,
replace directory separators with dots. JSON sites add one-based `cell` and
`cell_line` alongside the combined source line. Missing children of a known
package are unresolved imports. An unknown top-level name could also be an
uninstalled dependency. Check the `origin` of an external import before
assuming that a local file was deleted.

The input limit is 8 MiB including outputs and 16,384 cells per notebook.
Magic commands, invalid inputs and non-Python kernels produce partial-analysis
warnings. A leading `%%` skips a cell. A leading `%`, `!` or `?` skips a line.
`analyze imports` sets `partial` on a notebook target. Source positions refer
to saved code, independent of cell execution counters.

### Reviewing production use

```sh
pymapper check --select PM4 --production-only
pymapper explain app.api:upload --select PM4 --production-only
pymapper analyze impact app.api:upload
```

Normally a certain or likely call from a reachable test keeps the target and
its callees live. A name seen only in tests is weaker evidence. Those findings
carry `used-only-in-tests` and typically appear at `--confidence 10` or `50`.

`--production-only` (`analysis.production-only = true`) changes PM401–PM406.
It omits findings in test files and ignores their roots, calls, imports,
exports and name references. It also skips test configuration files with
[test directory or file names](rules.md#test-code), `pytest.ini` and commands
declared by nested test projects.
`test-caller` and `test-importer` identify direct test references set aside
when scoring a definition or module. A score of 100 can still mean deleting
the symbol would break a test. Inspect `explain` or `analyze impact` first.

Coverage still counts execution of production code. If your coverage report
includes test runs, use `--no-coverage` or supply a production trace.
Test files stay in the index for other rules and queries. The option leaves
rule selection and `analysis.include-tests-in-metrics` unchanged.

### Choosing the mode of a workspace member

Each file belongs to its nearest project unit. In auto mode, commands declared
in `[project.scripts]` or `[project.gui-scripts]` select application mode unless
the top-level package supplying the command also publishes a public API in its
`__init__.py`. Public definitions, explicit exports and package re-exports
provide that evidence. A sibling command can also belong to a library.
The unit must have a single explicitly exporting package. The sibling needs
a main guard and a runtime call into that package, either directly or through
its sole `main` function. A separate declared service or a conventional
root launcher can still select application mode. A library's command remains
a live entry point.

Dead-code checks follow literal launch commands independently of this mode
decision. Examples include `uvicorn app:serve`, `gunicorn pkg.web:create_app()`,
`python -m jobs.worker` and `python jobs/task.py` in Docker, Compose, Make
and Procfile commands. A computed attribute such as `app:$FACTORY` gives
possible use within `app`. Unknown module names stay unresolved. This scan
does not execute commands or expand variables. Complex shell scripts, YAML
indirection and container paths can fall outside the supported forms.

Standalone scripts and conventional launchers (`__main__`, `main`, `cli`,
`app`, `run`) also suggest an application. Ordinary guards inside packages
and demo guards beside other code remain live without deciding the mode.
Tests, private paths and examples do not decide the mode. A named launcher in
`tools/` or `scripts/` can. Collections with several published packages favour
library mode unless there is a declared command or a conventional root launcher.
In library mode, omission from a public module's `__all__` alone gives a public
definition confidence 70. An explicit import can still use that definition.

For ambiguous layouts, override individual units in `pymapper.toml` or use
`[tool.pymapper.unit-modes]` in `pyproject.toml`. Keys are exact directories
relative to the project root. Use `"."` for the root. A global `application` or
`library` mode takes precedence over the table.

```toml
[unit-modes]
"apps/client" = "application"
"libs/shared" = "library"
```

The root and nested `pyproject.toml` directories form units. The first-party
walk also recognises an existing local source directory from setuptools
`setup.cfg` (`[options] package_dir` with an empty key or
`[options.packages.find] where`) or a literal `setup.py` call such as
`setup(package_dir={"": "lib"})` or `setup(packages=find_packages("src"))`.
The Python forms require imports from setuptools. The scanner reads at most
128 KiB per metadata file and never runs build code. Use `src` for dynamic
or renamed package layouts.

### Reviewing module constants

Run `pymapper check --select PM406` to review uppercase ASCII names assigned
a numeric, string, bytes, boolean or `None` literal. The rule is opt-in,
including in preview mode. Selecting `deadcode`, `PM4` or `--all --preview`
includes it. A direct annotation with a value such as `STALE_PRICE: int = 2`
is supported. Calls, computed values, conditional assignments, unpacking,
rebindings and annotations without a value are skipped.

Explicit exports and detected reads are protected. Without another reference,
a public library constant scores 30, or 70 if a static `__all__` omits it.
Wildcard imports, possible dynamic access, bare configuration references and
test-only references cap confidence at 50. Use `--confidence 0` to include
these cases or `--production-only` to set test evidence aside. Try
`pymapper explain app:STALE_PRICE` for the binding and mode decision, even
when there is no finding. Verify external and dynamic consumers before editing.

## Output formats

`--output-format FORMAT` controls the check report. `--llm` is shorthand for
`--output-format llm`. Use one or the other. `-o FILE` or `--output-file FILE`
writes the report to a file. Warnings and timings use stderr.

| Format | Output |
|---|---|
| `human` | Grouped report with finding IDs. `--group-by file` switches from category grouping. |
| `llm` | Agent report with evidence, verification suggestions and a cap of 50 grouped items. `--limit 0` removes the cap. |
| `concise` | One `path:line:col: CODE message` line per finding. |
| `json` | Schema version 2 with `tool`, `root`, `min_confidence`, `findings` and `summary`. |
| `sarif` | SARIF 2.1.0 with rule metadata, source spans and baseline fingerprints. |
| `github` | GitHub Actions annotations with source ranges. |

`check --statistics` reports counts by rule, in descending frequency, as text
or a JSON array of `code`, `name` and `count`. `--stats` reports performance
on stderr, including timings, files, lines, cache results and peak RSS.
`facts_bytes` and `metrics_bytes` count the retained table rows. File headers,
unused capacity and temporary working memory are excluded from these two counts.
See [measurement details](benchmarks.md#correctness-branch).
`--show-files` lists loaded Python paths and `--show-settings` prints effective
TOML. Neither needs to run the rule analyses.

Agent reports list category totals when the item cap hides results. Verification
commands preserve project paths, directory changes and analysis options. For
inline TOML containing strings or tables, Pymapper prints a rule lookup and
asks you to supply the original overrides when explaining a finding.

### JSON

Locations use one-based lines and byte columns. A finding contains its `code`,
`id`, `name`, `severity`, `confidence`, `path`, `line`, `col`, `end_line`,
`symbol`, `message` and `fix`. Preview findings also carry `"preview": true`.
Unknown locations or symbols can be null. Additional fields depend on the rule.

- Metric rules give `value` and `threshold` for the first measured limit.
- PM301 gives `cycle.size`, all `members` of the strongly connected component
  and an example `witness` loop. Its `timing` describes that witness. Each
  entry in `edges` has `from`, `to`, `kind` and a `site` with `path`, `line`
  and `col`. `eager_modules` counts distinct members on any eager cycle.
- PM401–406 can give `reasons` for the score.
- PM501 retains both source ranges. `code_lines` and `other.code_lines`
  count lines where comparable code tokens start in each range. Docstrings,
  comments, blank lines, imports and overload signatures do not count.
  Each copy reports one best match. `summary.rules.PM501.count` counts
  copy findings and `pairs` counts distinct unordered links among those
  findings. Three copies can produce three findings and two reported pairs.
  The human and LLM reports show one row per pair. File filters, suppressions
  and baselines remove individual findings. If only one side remains, it
  still identifies its partner.
- `summary.incomplete` is present for partial analysis. It counts files with
  parser recovery, read and walk errors, skipped targets and flags an empty
  project. SARIF reports these under `runs[].properties.incomplete`. Recovery
  preserves usable findings and prints a bounded warning on stderr.
- `summary.rules` maps each reported rule code to its `count` and documentation `url`.

SARIF declares the source root in `originalUriBaseIds` and gives one-based Unicode
code point columns. It rereads each affected source file at most once to convert
byte offsets. If that source is unavailable, it omits columns that need conversion.
Related locations show the other duplicate or the other members of a cycle.
For PM501, run properties include `duplicatePairs` and `duplicateFindings`.
Result properties include `codeLines` and `otherCodeLines`.
For notebook copies, SARIF properties identify the starting cell and the
virtual Python line range. No physical line in the notebook JSON is implied.
Scored dead-code results include `properties.reasons`.

## Suppressions, per-file ignores, baselines

Put `# pymapper: ignore[PM401]` on a reported line to suppress one rule.
Use comma-separated selectors for several or a bare `# pymapper: ignore` for
all. A bare `# noqa` or `# noqa: F401` suppresses PM405 on the import line.
A standalone `# noqa` on a separate line has no effect on the following imports.

For file-wide PM405 suppression, put `# ruff: noqa` or `# flake8: noqa` in the
opening block of comments before the first Python statement. A list such as
`# ruff: noqa: E501, F401` must include F401. Other codes and malformed lists
leave PM405 enabled. These directives affect no other Pymapper rule.

Pymapper recognises generated headers such as `# Generated file. DO NOT EDIT`,
`# Generated by the protocol buffer compiler. DO NOT EDIT!`,
`# Auto-generated by tools/schema.py`, `# @generated` and `# <auto-generated>`.
Generated files keep their import and call evidence, cycle and contract checks,
dependency checks and project counts. Project-wide checks skip their PM1, PM2,
PM4 and PM5 findings and summary rankings. Name a file or subdirectory directly
to include it again, for example `pymapper check --select PM4 gen/messages.py`.
A shebang, executable permissions or a main guard keeps a script in scope.

For vendor directories or other custom paths, set `[rules.per-file-ignores]` in a
standalone config.

```toml
[rules.per-file-ignores]
"tests/" = ["deadcode"]
"generated/**" = ["complexity", "duplicates"]
```

```bash
pymapper check --baseline .pymapper-baseline.json --update-baseline
pymapper check --baseline .pymapper-baseline.json
```

The first command atomically replaces the baseline with the current findings
and exits 0 on success. With no CLI or configured baseline path, the update
writes `.pymapper-baseline.json` at the project root. To apply it, pass
`--baseline FILE` or set `baseline` in TOML. Use the same scope and rules when
updating the file. An intentional path or rule filter can replace entries
from other checks. An update with skipped, unreadable or partially parsed
inputs exits 2 and leaves the baseline unchanged.

Baseline keys include the rule, qualified symbol or path, and stable message
arguments. Moving a function or changing the value of an existing metric
violation typically leaves the baseline key unchanged. Repeated findings with the same key receive distinct IDs
in source order. The baseline hides the first matching occurrences. Positional
filters, confidence and baseline filtering preserve the surviving IDs, including
any extra digits needed to tell similar IDs apart. SARIF keeps the original
`pymapperKey/v1` fingerprint and adds `pymapperOccurrence/v1` for individual sites.

## Watch mode

`check -w` or `check --watch` checks once and then monitors the project root
using FSEvents on macOS or inotify on Linux. Saved edits update the index and
resolution incrementally. Rules run again on the updated program. Changes to
project configuration, including a custom `--config FILE`, cause a reload.
After a failed reload, correct the file to retry. Stop with Ctrl-C.

With dead-code checks or PM602 enabled, edits to runtime command files
or `alembic.ini` also trigger a reload.

With dead-code checks enabled, adding, replacing or deleting a file matching
`analysis.config-evidence-globs` refreshes the evidence. The same ignore and
exclusion rules apply as in a fresh check. The report written with `-o` is
excluded to avoid feedback. Configured baselines, native evidence files and active coverage reports
are watched even outside the project. Keep their parent directories in place.

Watch mode skips PM501 and rejects duplication as the sole check. Third-party
sources and the standard library are outside the watch scope. Restart after
changing worker count, installing dependencies or moving an external report
directory. Unconfigured files outside the input trees are ignored.

## Editor diagnostics

Configure an editor's language client to launch `pymapper server` over
standard input and output, one process per local workspace. For example,
use this argument list for the stable defaults plus unused imports.

```json
["pymapper", "server", "--extend-select", "PM405"]
```

The server publishes project diagnostics after initialization and follows
saved changes with the incremental checker used by `check --watch`. It uses
the editor's workspace root unless you supply `-C`. The same project settings,
analysis flags, suppressions, confidence threshold and configured baseline
apply. Logs go to standard error. Leave standard output for the protocol.

The client must send `textDocument/didSave`. Changes to other files, including
renames and deletions, can be sent via `workspace/didChangeWatchedFiles`.
A `workspace/didChangeConfiguration` notification reloads the project.
A save can update findings in other modules. The server sends empty lists
to clear resolved diagnostics. It signals incomplete checks and invalid settings
through `window/showMessage` and retries after the next update. A deletion
notification refreshes the project because a deleted path can be a directory.

Pymapper implements saved-workspace diagnostics using the
[Language Server Protocol 3.17](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/).
Positions count UTF-16 code units. Unsaved edits, code actions, navigation
and virtual notebook diagnostics are outside this version. Notebook cells
still supply references to Python code. The watch limitation on PM501 applies.

## Explaining findings

`pymapper rule PM401` reads static rule documentation. `pymapper explain
PM401-e3b2` reanalyses the project, finds the corresponding ID and shows
source, evidence and related code. A symbol such as `app:main` is also valid.
Use `--llm` to request agent output. Supply the same project, configuration,
coverage, mode and `--production-only` setting used for the report. PM6 explanations include the distribution,
mapping evidence, owning manifest and relevant import sites. PM604 also shows
the dependency chain. An inherited machine format falls back to human output
for `explain`. An explicit unsupported `--output-format` remains an error.

## Query subcommands

Run project queries under `pymapper analyze`. Without a subcommand it runs
`summary`. Use `-C DIR` to query another project.

| Query | What it shows |
|---|---|
| `summary [PATH]...` | Counts, resolution, import cycles and hotspots. `--top N` limits each ranking (default 10). `--include-tests` and `--all-origins` widen the rankings. |
| `callers SYMBOL` | Direct callers and sites. Add `--depth N` or `--transitive` to follow more hops. |
| `callees SYMBOL` | Direct callees with the same traversal controls. |
| `impact SYMBOL` | Transitive callers, value references, affected tests and importing modules. `--depth N` bounds call traversal. |
| `path FROM TO` | A shortest call chain. `--imports` selects an import chain, `--max-len N` bounds the search and `--node` restricts the endpoints. |
| `imports SYMBOL` | Imports in both directions. Use `--direction in` or `out`, `--runtime` to omit type-only imports, or `--depth N` to group by package. |
| `cycles` | Import cycles, optionally through `--symbol NAME`. Add `--calls` with a symbol to inspect recursion. |
| `deps [PATH]...` | [Dependency usage and scorecards](deps.md). `--all` includes unused distributions and `--score` adds grades. |

`summary` counts each import row once. Loaded imports and known external
modules (standard library or installed distribution) count as resolved.
The unresolved count includes unknown external imports, dynamic targets,
missing names, missing submodules and invalid relative imports. The displayed
percentage uses all import rows as its denominator.

The most-called ranking counts distinct certain and likely callers of each
definition. It excludes self-recursion. Possibilities and override-only links
are listed separately. Compare an entry with `analyze callers SYMBOL --scope
node --edges likely --no-overrides`. Test filtering and positional paths apply
to every ranking. A namespace package needs an eligible file in its subtree.

`imports`, `cycles` without `--calls` and `path --imports` skip call resolution
and construction of the call graph.

`imports` reports unresolved child imports at the source location with their
status. They create no graph edge to the nearest loaded parent package.

Absolute literal names passed to `importlib.import_module` or `__import__`
show up as `literal-load` sites, including common import aliases. A method
called on a loaded module has a possible target. Simple package exports
listed in `__all__` and imported and returned by `__getattr__` can also give
possible call targets. Computed names and arbitrary lookup tables may escape
resolution. For `__import__("pkg.child")`, the inferred receiver is `pkg`.
A nonempty literal `fromlist` selects the child. Computed `fromlist` values
leave the return target unknown.

A literal supplied directly to `exec` or through a simple assignment can
contribute a `generated-import` site. Pymapper checks up to 4 KiB of source
and only complete statements before the first interpolation of an f-string.
It never executes the string. These loads contribute import and dependency
evidence without introducing ordinary import bindings or unused-import reports.

`cycles` prefers a witness using only unguarded module-level or class-body
imports. A `--symbol` query keeps a requested module in the witness even
when an eager cycle exists elsewhere in the same component. Guards can run
immediately. A function-local or explicitly lazy import still contributes a
dependency. Only type-checking imports are omitted by default among those
timing categories.

### Symbols

A symbol can be a qualified ID (`pkg.mod:Class.method`), dotted path
(`pkg.mod.Class.method`) or unique suffix (`Class.method`, `method`).
Ambiguous and unknown names exit 2 and list candidate matches, when available.
Sibling definitions with the same name get `#2`, `#3` and so on. An overload
implementation uses the plain name. Pymapper recognises `typing.overload`,
`typing_extensions.overload` and the `_overload` and `_overload_method`
decorators from `torch.jit` and `torch._jit_internal`, including aliases.
A local decorator with the same spelling does not mark a signature.
Quote symbols with shell metacharacters.

`callers`, `callees` and `impact` default to a single function or the full
subtree of a package, module or class. Override with `--scope node` or
`--scope subtree`. For call queries `--edges certain` keeps statically known
targets, `--edges likely` also follows inferred calls, and `--edges possible`
(the default) includes guesses. `--no-overrides` excludes dispatch edges.

Calls on freshly constructed objects and straight-line reassignments use
the inferred receiver. For a simple `if` or `else` with a single assignment,
the resolver distinguishes calls in each arm, skips paths with direct
returns and retains alternative instances or class aliases at a join.
Nested control flow, multiple assignments in a branch and `try` blocks can
leave additional possible targets. Receiver hints are bounded to eight alternatives. Dense expressions with
31 or more calls before an assignment on one line can remain unresolved.

Simple class annotations on parameters can suggest possible targets.
For a `Protocol`, Pymapper compares up to 32 required method names against
up to 64 candidate classes, including inherited methods. This does not
prove signature compatibility or establish which instance the caller passed.

Caller, callee and impact results distinguish resolved paths, possible paths
and paths that require override dispatch. JSON `summary.results` counts all
matching rows before the display limit. `resolved` is `certain` plus `likely`.
Adding `possible` and `dispatch_only` accounts for all results. An override
definition marks a dispatch link. If the same pair also has a qualifying call,
the counts use the call confidence.

For a function or class, `impact` also locates direct reads such as a callback
passed to `sorted`, a returned function or a stored bound method. Each `[value]`
row identifies the containing scope and the read site. JSON keeps these edges in
`references`, separate from `results` and `importers`. A read can change the
behaviour of its owner without establishing a call. This query reopens candidate
Python files, so run it on a consistent checkout. It uses the same lexical and
receiver hints as calls. Aliases carried through containers or arbitrary factories
can have further uses that the query cannot see.

`impact` reports module exposure separately. Importing a module alone does
not prove a symbol was used. JSON `tests` counts all call-graph results in tests.
`test_callers` counts resolved test callers and `test_importers` counts test
modules importing the target's module. Text
and agent output show at most ten importer examples by default. Use
`--limit 0` to see all matching rows.

A missing path or zero resolved callers still leaves open the possibility
of callbacks, runtime dispatch or external callers. Import cycles can include
function-local and explicitly lazy imports. A cycle in the dependency graph
does not necessarily cause an import-time failure.

### Query output

Choose `human`, `concise`, `json` or `llm`. Graph query JSON includes the absolute
project `root` for resolving relative paths. For queries returning rows,
`--limit N` caps the displayed results (200 by default, 50 with `--llm`).
Use `--limit 0` for all rows. `imports` applies the limit per direction.
Use `--top` for summary rankings. `deps` limits the agent report only.
Positional paths after the symbol filter result rows. `path` takes only its
two endpoints. Summary counts cover the entire load even when paths restrict
the rankings.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Clean check, successful inspection or successful baseline update |
| 1 | Reportable findings, or no path found by `analyze path` |
| 2 | Usage, configuration, baseline or fatal I/O error |

`check -e` or `check --exit-zero` returns 0 even with findings. Warnings
about unreadable or excluded inputs can accompany a successful run. See the
[known limitations](limitations.md) for cases requiring additional verification.
