# Inspecting dependencies

Run `pymapper check --select dependencies` to find packaging issues, or
`pymapper analyze deps` to inspect usage and optional scorecards. The latter
reads the virtual environment and exits 0 on success, regardless of grades.

```bash
pymapper check --select dependencies
pymapper analyze deps --score
pymapper analyze deps src/api --all --output-format json
```

## Loading

`analyze deps` uses the project and cache selected by the [CLI](cli.md#project-root).
It always loads installed third-party code. Supply `--venv DIR` to choose a virtual
environment and `--include-stdlib` to also load the standard library. With no
virtual environment the list is empty and Pymapper warns on stderr.

Positional paths restrict which first-party files count as users. For example,
`pymapper analyze deps src/api` reports usage by files under `src/api`. Imports
and calls are still resolved across the project.

## Flags

| Flag of `analyze deps` | Effect |
|---|---|
| `--score` | Add the scorecard columns and a JSON `scorecard` object. |
| `--all` | Show every distribution, including ones with no observed use. |
| `--output-format FORMAT` | Choose `human`, `concise`, `llm` or `json`. |
| `--llm` | Group by usage and give caveats about static analysis. |
| `--limit N` | Limit the agent report to N items. Use 0 for all items. |
| `--stats` | Print timings, counters and peak RSS on stderr. |

## Usage columns

Computed on every run (never cached), from the first-party files in `PATHS`:

| column / JSON field | meaning |
|---------------------|---------|
| `importers` | first-party files importing the distribution (`import_rows`: their import rows) |
| `modules_used` (JSON) | distinct packages / modules of it imported directly |
| `names used` / `api_used` | distinct classes and functions imported or called directly, including private names |
| `public API` / `scorecard.public_api` | separate count of public names available with `--score` |
| `calls` / `call_sites` | call edges from first-party code into it (one per call site and target) |
| `loc reached` / `loc_reached`, `loc` | lines of its code reachable from first-party code, out of all its loaded lines (stubs included) |

Reachability is a breadth-first search from every node (module and definition) of the
first-party files in scope over: call edges at least `likely` (unique-method-name guesses
would link first-party code to arbitrary libraries), import edges that are not type-only
(importing a module runs its module-level code) and edges from a module to its parent package
(importing `a.b` runs `a/__init__.py`). It is transitive across distributions: code of `urllib3`
that `requests` calls on behalf of first-party code counts for `urllib3`. Lines are exclusive
per node: a reached module counts its lines outside definitions, a reached class its body
outside methods, a reached function its own lines. Calls through attributes the resolver cannot
type (a value returned by a library call, a parameter) are not followed, so `loc reached` is a
lower bound.

A distribution that first-party code imports but whose code is not loaded (compiled modules
only, no `RECORD` file list) is listed with `- (code not loaded)`.

## Scorecard

Computed once per distribution and cached in `scores.pmc` in the cache directory, keyed like
the distribution's facts segment (normalized name, version, hash of its `RECORD`) plus the
scorecard version: a warm run computes none. Editable installs and distributions without a
`RECORD` are scored on every run. A scorecard depends only on the distribution's own code and
on how its imports resolved, never on the project or the configuration: thresholds are the
built-in defaults so scorecards compare across projects. Stub files (`.pyi`) are counted
(`stub_files`) but not measured.

| field | meaning |
|-------|---------|
| `files`, `stub_files` | loaded `.py` files / `.pyi` files |
| `loc`, `code_lines` | lines of the `.py` files, without docstrings |
| `classes`, `functions` | methods and nested functions included, `@overload` signatures excluded |
| `public_api` | classes and functions with a public dotted path (no package, module, class or enclosing function starting with `_`; not nested in a function; dunders excluded), plus those re-exported by a public module (`__all__`, `import x as x`, public names of an `__init__` without `__all__`) |
| `cc_mean`, `cc_max` | McCabe complexity per function (ruff C901 semantics) |
| `cognitive_mean`, `cognitive_max`, `nesting_max` | cognitive complexity per function, deepest block nesting |
| `hotspots`, `hotspot_density` (`hot/kloc`) | functions over at least one default function threshold (McCabe 10, cognitive 15, nesting 4, 60 code lines, 6 parameters), and their number per 1000 code lines |
| `mi_mean`, `mi_min` | maintainability index (0-100) of the functions, mean weighted by line span, and lowest |
| `internal_edges`, `fan_out_mean`, `fan_out_max` | import edges between its modules (type-only imports excluded), per module and at most |
| `cyclic_modules` | modules in an import cycle inside the distribution |
| `external_deps` (`deps`) | distinct other distributions and unattributed top-level packages it imports (stdlib and first-party code excluded), as resolved when the scorecard was computed |
| `score`, `grade` | see below; `null` / `-` for a distribution without functions |

### Grade

Four sub-scores in `[0, 1]`, with `clamp01(x) = min(max(x, 0), 1)`:

```
hotspots        H = 1 - clamp01(hotspot_density / 15)
maintainability M = clamp01((mi_mean - 25) / 40)
complexity      C = 1 - clamp01((cc_mean - 1.5) / 5)
coupling        K = 1 - 0.5 * clamp01(2 * cyclic_modules / files)
                    - 0.5 * clamp01((fan_out_mean - 1) / 4)

score = 100 * (0.30 H + 0.25 M + 0.25 C + 0.20 K)
grade = A if score >= 85, B >= 70, C >= 55, D >= 40, else F
```

The ranges were calibrated on a virtualenv of 491 distributions (477 with functions, 16.2M
lines of `.py` code): the median score is 70 and the grades split A 19%, B 32%, C 35%, D 12%,
F 2%. A grade says how a distribution's code compares with typical published Python code on
these four axes; it says nothing about correctness, security or maintenance activity. Size is
reported but not graded.

## JSON

```bash
pymapper analyze deps --score --output-format json
```

Schema version 2 contains `tool`, `distributions` and `summary`. Distributions are
sorted by normalised name then version. Each row includes `name`, `version`,
`loaded`, `used` and the [usage fields](#usage-columns). With `--score`, the
`scorecard` field is null for a distribution without loaded code. The summary
counts distributions, used and listed distributions, first-party files and,
if requested, computed and cached scorecards.

## Hygiene

`pymapper check` includes PM601 (undeclared dependencies) and PM603 (private
imports) by default. PM602 (unused dependencies) joins the default set with
`--preview`. Use `--select dependencies` to run all four checks, including PM604
(transitive dependencies). When enabled, PM604 replaces PM601 for a dependency
whose presence Pymapper can trace to a declared requirement.

```bash
pymapper check --select dependencies
pymapper check --select PM601,PM603 --confidence 60
pymapper check --select dependencies,cycles --output-format github
```

These [rules](rules.md#dependencies) share the ordinary `check` output formats,
suppressions, baseline and exit codes. A path filter excludes findings when
their location falls outside it. In particular, `pymapper check src` can hide
unused dependency findings reported in a top-level `pyproject.toml`.

The checks read installed metadata without parsing third-party code. Use
`--include-deps` only when you also need analysis of installed sources.

### Declarations

Every project unit (the project root and each directory below it with a `pyproject.toml`)
declares its own dependencies; a file is checked against the nearest unit that declares any
(a `pyproject.toml` with only tool configuration declares nothing). Declared means listed in:

| table | kind |
|-------|------|
| `[project] dependencies` | main (PM602 checks these) |
| `[project.optional-dependencies]` | optional |
| `[dependency-groups]` (PEP 735) | group |
| `[tool.poetry.dependencies]` | main (`optional = true`: optional; `python` ignored) |
| `[tool.poetry.dev-dependencies]`, `[tool.poetry.group.*.dependencies]` | group |
| `[tool.uv] dev-dependencies`, `[tool.pdm.dev-dependencies]` | group |

Requirement strings are PEP 508; names are compared PEP 503-normalised (`PyYAML` = `pyyaml`)
and extras are kept (`requests[socks]`). A unit whose `[project] dynamic` lists
`dependencies` is not checked by PM601, PM602 and PM604 (warning), unless it keeps them in
`[tool.poetry.dependencies]` (Poetry 2), which are then read as its main dependencies; one that lists
`optional-dependencies` is not checked by PM601 and PM604. Without any declaration, these rules
report nothing (warning); PM603 needs none. A declared dependency that is installed but
provides no importable name is a meta-package (`pydantic-ai` installs nothing and requires
`pydantic-ai-slim`, which provides `pydantic_ai`): what it requires directly (with the
requested extras) counts as declared, and it is used when one of those is imported (editable
installs and project units are never meta-packages). Imports of the project itself or of another unit
(a workspace member) are never undeclared, and a workspace member imported through its
first-party package counts as a used dependency of the importing unit. The development groups
(`[dependency-groups]`, `[tool.uv] dev-dependencies`, ...) of a uv workspace root (a
`pyproject.toml` with `[tool.uv.workspace]`) count as declared for the test code (as
`analysis.include-tests-in-metrics` defines it: `tests` packages, `test_*.py`, `conftest.py`,
...) of every unit below it: tools such as `pytest` are usually declared once there and
installed for the whole workspace. They do not count for production code, and the root's main
and optional dependencies never do: a member must declare what it imports at run time.

A `pyproject.toml` takes `# pymapper: ignore[PM602]` comments on the line of a requirement (a
`#` inside a TOML string is not a comment), and `per-file-ignores` patterns match it like any
file (`"pyproject.toml" = ["PM602"]`, `"libs/*/pyproject.toml" = [...]`).

### Runtime dependencies

PM602 also checks project entry points and literal commands in Makefiles,
Dockerfiles, Compose files and Procfiles. It matches commands to distribution
names or installed `console_scripts` and `gui_scripts` aliases. An installed
plugin registration alone caps confidence at 50 because another program may
load the plugin. A command in a workspace member counts for that member's
effective manifest.

For services provisioned outside the project, list the distribution names
in `pymapper.toml`. This applies to PM602 across the project. It leaves
undeclared imports and individual symbol checks unchanged.

```toml
[analysis]
runtime-dependencies = ["ipykernel", "my-kernel-provider"]
```

Pymapper reads installed `entry_points.txt` only for otherwise unused
declared dependencies. Each scan considers up to 128 command files and 128
installed candidates, with separate 2 MiB budgets and a 128 KiB limit per
file. Check runtime use manually before removing a dependency.

### Mapping imports to distributions

Only absolute imports are mapped (relative imports are first-party). For each import row:

1. a module that resolves to loaded code: first-party code is never a dependency, stdlib code is
   ignored, a third-party group gives its distribution;
2. otherwise the top-level name: the stdlib table, then the distributions whose
   `top_level.txt` or `RECORD` (or editable-install mapping) list it; for a name several
   distributions share (namespace packages such as `google`), the distribution whose `RECORD`
   lists the imported module (`google/protobuf/__init__.py` -> `protobuf`), else any of them;
3. otherwise a built-in table of import names whose distribution is named differently (`yaml`
   -> `PyYAML`, `PIL` -> `Pillow`, `sklearn` -> `scikit-learn`, ... about 60 entries), else a guess
   from the name itself. A name several distributions provide (`cv2`: `opencv-python`,
   `opencv-python-headless`, `opencv-contrib-python`, ...; `faiss`; `Crypto`) is declared by any
   of them; a finding names the first.

The confidence of PM601, PM602 and PM604 says which step answered: 100 for installed metadata,
90 for the table, 60 for a guess (below the default gate of 80, so a project without a venv
only sees the table's answers by default). A fallback for `ImportError` or
`ModuleNotFoundError` caps confidence at 50. If the first matching handler
raises directly, the dependency remains required. Conditional raises and
possible earlier returns can still allow recovery. A broad `except Exception`
alone does not make an import optional. Pymapper keeps deliberate import
probes out of PM405 even when they rethrow.

A declared dependency that installs no importable name (a
command-line tool, a meta-package none of whose requirements is imported) is reported unused
with confidence 50; one that is not
installed is matched by its table entries and its guessed import name (`attrs`: `attr` and
`attrs`). PM601 and PM604 are reported once per import statement and distribution, at the
module token: `from yaml import (\n    safe_load,\n    dump,\n)` is one PM601 on its first
line, where one `# pymapper: ignore[PM601]` suppresses it.

PM604 (off by default) follows `Requires-Dist` from the installed declared dependencies,
transitively, honouring requested extras (`requests[socks]` pulls in `PySocks`; `requests`
alone does not), and names the declared dependency that pulls the import in. The `METADATA`
headers are read lazily, once per distribution reached, and only when an import is undeclared.

PM604 evaluates common [environment markers](https://packaging.python.org/en/latest/specifications/dependency-specifiers/#defined-environment-marker-fields)
without running Python. It uses the virtual environment for Python versions and the host
for platform checks. Each distribution accumulates requested extras across dependency paths.
Only equality tests activate an extra. Version checks support numeric release versions,
wildcard equality and compatible releases. Unsupported comparisons, unknown fields,
prerelease versions and malformed or excessively nested markers cannot establish a
transitive dependency. An undeclared import can still produce PM601 in these cases.

PM603 flags a component starting with `_` in the import path or the imported name of
third-party code (`pkg._internal`, `from pkg import _helper`), reported up to that component
(a private module once per statement, at the module; a private name at the name);
dunders (`__version__`) and the lone `_` (`from pkg import _`, the gettext idiom) are not
private. It needs the code to be known third-party (loaded, or attributed to an installed
distribution), never a guess.

## Cost

Measured numbers are in [`benchmarks.md`](benchmarks.md#deps-s61) (hygiene:
[`benchmarks.md`](benchmarks.md#dependency-hygiene-s62)). Scorecards cost one pass over
the definitions and module edges of the scored distributions (19 ms on one thread, 5 ms on 14,
for 491 distributions and 16.2M lines; 0.1 ms warm), usage one pass over the first-party imports and the call
edges plus a BFS over the call and import graphs (20 ms). Loading the venv and resolving calls
dominate, as for `check --include-deps`.

Dependency checking costs one pass over the first-party import rows (O(1) per row: 1 ms for 1,803 files,
7.6 ms for 901k import rows) plus one TOML parse per unit; it loads no third-party code unless
`--include-deps` is given, so a warm run takes about as long as a warm `check` (107-158 ms against
170 ms). PM604 adds the parallel reads of the `METADATA` of the distributions reachable from the
declared ones (16 ms for 394 files).
