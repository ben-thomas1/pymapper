# Evaluating Pymapper

Run these from the repository root. The runner builds the release CLI once
and runs each check or query in a fresh process with caching disabled. It
never imports or executes the fixture's Python code.

```sh
cargo xtask evaluate                         # all locally available projects
cargo xtask evaluate small                   # focused examples
cargo xtask evaluate workspace               # a single named project
cargo xtask evaluate requests --strict       # fail on a missed or incorrect label
cargo xtask evaluate --bin target/release/pymapper
cargo xtask evaluate --strict --snapshots /path/to/main/checkout/sample_python
```

## Where the files live

These optional evaluations live outside the [Cargo test inputs](../../tests/).
Small cases live alongside their labels in this directory.
For external projects, Git tracks just the manifest, patch and expectations.
Each package has one editable tree in the ignored `sample_python/` directory. Both layouts keep [expected.json](small/unused/expected.json)
and optional `regressions.json` outside the scan so the annotations cannot
affect config evidence. A linked worktree can use `--snapshots DIR` to share
the five editable trees from another checkout.

```text
xtask/evaluation/
├── small/unused/          source/ and expected.json
├── medium/pluggy/         source.toml, bugs.patch and expected.json
└── large/pandas/          source.toml, bugs.patch and expected.json

sample_python/
├── cpython/
├── pandas/
├── pathspec/
├── pluggy/
└── requests/
```

Check a single directory for the package's own configuration and import
roots. A check of the parent runs one combined analysis. The evaluator runs
each package separately.

```sh
target/release/pymapper check sample_python/pluggy --select cycles
target/release/pymapper -C sample_python/pandas analyze
target/release/pymapper check sample_python --statistics
```

Each label gives the rule, relative path, line, qualified symbol (or null),
expected result and a reason. Read the label before changing an expectation.
The source location refers to the edited copy. Both locations of a duplicate
pair count separately.

## Scoring

The original `expected.json` labels still run together at the project's
normal confidence threshold, using just the rules in that file. A positive
label requires an exact match on rule, path, line and symbol. A clean
control fails if a matching finding appears. Other diagnostics count as
**unlabelled**. They do not affect scoring or strict mode. These cases
measure detection of specific annotated problems and controls. They cannot
establish precision across an entire package.

A normal run reports disagreements and exits 0. Add `--strict` to return 1
for any disagreement, including a wrong edge, score or explanation.
Runner errors, malformed expectations,
and requests for an unavailable snapshot return 2. An untargeted run skips
absent snapshot directories. Per-project times include validation and all
CLI invocations. Use `check --stats` for phase timings.

## Adding regression expectations

Place `regressions.json` next to the original labels. It can also stand alone
in a project with only graph checks. Include at least one of the following
nonempty arrays. Every expectation needs a short `why`.

| Array | What it verifies |
|---|---|
| `findings` | Extra `reported` and `clean` labels using the same fields as `expected.json`. They run separately to preserve the original rule selection and totals. |
| `scores` | Exact location and symbol plus numeric `confidence` and the complete set of `reasons`. This check uses `--confidence 0` and requires the finding to exist. See [pandas](large/pandas/regressions.json). |
| `queries` | Direct edges, shortest paths or specific evidence lines from `explain`. Each query runs once. |

For example, [protocol](small/protocol/regressions.json) verifies the concrete
method's caller and excludes it at the stricter threshold.

```json
{
  "queries": [
    {
      "query": "callers",
      "target": "app:Memory.read_row",
      "results": [
        {"symbol":"app:display", "edge":"call", "confidence":"possible", "file":"app.py", "line":14, "col":11, "sites":1}
      ],
      "why": "The annotated reader can be a Memory instance."
    },
    {
      "query": "path",
      "from": "app:display",
      "to": "app:Memory.read_row",
      "threshold": "likely",
      "results": [],
      "why": "A structural match alone cannot satisfy the likely threshold."
    }
  ]
}
```

- `callers`, `callees` and `impact` use a qualified `target` and compare the full
  direct result set in any order (`--scope node --depth 1 --limit 0`). Supply
  the first site as a project-relative `file`, one-based `line` and one-based
  byte `col`, plus the number of `sites`. An empty array requires zero results.
- `edge` distinguishes `call` and `dispatch` using the JSON dispatch flag.
  [Callback impact](small/callback/regressions.json) also includes every
  `value` edge from the separate `references` array. Each value read is a
  single site, so omit `sites`. Importers are outside these edge expectations.
- `path` uses distinct qualified `from` and `to` endpoints with `--node`.
  List each step's destination symbol and edge in order, omitting `sites`.
  The final step must reach `to`. An empty list requires the no-path JSON
  result and exit 1.
- Every edge has a `confidence` of `certain`, `likely` or `possible`. Optional
  `threshold` selects the same levels for traversal. Set `overrides` to
  `false` to disable dispatch links. See [inheritance](small/inheritance/regressions.json).
- `explain` takes a qualified `target`, one `rule` and a nonempty `evidence`
  list. It uses `--confidence 0` and compares whole trimmed lines within the
  human Evidence section. Quoted source and hints cannot satisfy it. Use the
  typed JSON checks for locations, confidence, reasons and edge kinds.

The runner rejects unknown fields, repeated labels within a set and paths
outside the project. Fixtures cannot supply arbitrary commands or flags.

## Corpus size

Measured with Tokei 15 on the edited copies. Count only the inputs to the
analyser. A plain `tokei` skips Git-ignored source trees. List the five
projects explicitly to exclude unrelated local files.

```sh
packages=(sample_python/{cpython,pandas,pathspec,pluggy,requests})
tokei --no-ignore -t Python "${packages[@]}"
tokei --no-ignore -t Python xtask/evaluation/*/*/source "${packages[@]}"
```

| Input | Python files | Lines | Code | Seeded locations | Clean controls |
|---|---:|---:|---:|---:|---:|
| Standalone programs | 21 | 360 | 245 | 24 | 33 |
| Focused multi-file examples | 22 | 102 | 69 | 15 | 5 |
| [Pluggy 1.7.0](medium/pluggy/expected.json) | 13 | 2,110 | 1,698 | 5 | 3 |
| [Pathspec 1.1.1](medium/pathspec/expected.json) | 31 | 4,477 | 3,619 | 5 | 3 |
| [Requests 2.34.2](medium/requests/expected.json) | 19 | 6,393 | 4,941 | 4 | 2 |
| [pandas 3.0.5](large/pandas/expected.json) | 1,462 | 638,801 | 516,510 | 4 | 2 |
| [CPython 3.15.3](large/cpython/expected.json) | 2,064 | 1,086,361 | 870,716 | 4 | 2 |
| **Total** | **3,632** | **1,738,604** | **1,397,798** | **61** | **50** |

## Standalone programs

Each directory isolates one script with its own project root. Twenty contain
deliberate issues. The protocol example is a clean control. To see the
source and exact expected locations, open a case below and its sibling
`source/` directory. Run an individual check with `cargo xtask evaluate NAME`.

| Labels | Behaviour under test |
|---|---|
| [async_worker](small/async_worker/expected.json) | Awaited consumer and abandoned batch consumer |
| [branch_budget](small/branch_budget/expected.json) | McCabe complexity just over the default maximum |
| [callback](small/callback/expected.json) | A live callback also referenced by dead code |
| [class_factory](small/class_factory/expected.json) | Two classes returned by a factory and one obsolete implementation |
| [closure_factory](small/closure_factory/expected.json) | A returned closure and an unused nested function |
| [context_cleanup](small/context_cleanup/expected.json) | An implicit context manager exit that calls a helper |
| [dispatch_table](small/dispatch_table/expected.json) | Two registered functions and one removed operation |
| [docstring_length](small/docstring_length/expected.json) | Six-line threshold with a long docstring excluded |
| [duplicates](small/duplicates/expected.json) | Both locations of the same computation |
| [import_aliases](small/import_aliases/expected.json) | Used and unused aliases on the same line |
| [inheritance](small/inheritance/expected.json) | Unused method, unused class and a super call |
| [lazy](small/lazy/expected.json) | Unused and referenced Python 3.15 lazy imports |
| [nested_orders](small/nested_orders/expected.json) | Cognitive complexity and nesting on one function |
| [orphan_chain](small/orphan_chain/expected.json) | Dead exporter, its private helper and a shared live conversion |
| [parameter_limit](small/parameter_limit/expected.json) | Seven versus eight parameters, excluding self and including keyword-only arguments |
| [property_read](small/property_read/expected.json) | Access through a property and an unused method |
| [protocol](small/protocol/expected.json) | Structural typing and a method called via a protocol |
| [registry](small/registry/expected.json) | A decorator-based callback registry |
| [sorting_key](small/sorting_key/expected.json) | A key function passed to sorted and an obsolete alternative |
| [suppression](small/suppression/expected.json) | Ruff F401 and Pymapper suppressions beside an unrelated noqa |
| [unused](small/unused/expected.json) | An uncalled function beside an entry-point call |

## Multi-file projects

The small tier also includes [layers](small/layers/expected.json) for
transitive dependencies and [test_guard](small/test_guard/expected.json)
for entry-point detection. The medium tier retains a compact
[application](medium/application/expected.json), [library](medium/library/expected.json)
and [workspace](medium/workspace/expected.json) for configuration and package boundaries.

The five real projects have manual edits documented in their patches.

| Edits | Coverage |
|---|---|
| [Pluggy](medium/pluggy/bugs.patch) | An eager type import closes a cycle between tracing and plugin management. The other edits leave an unused helper, method, import and exception. |
| [Pathspec](medium/pathspec/bugs.patch) | Five traversal options exceed the parameter budget. Backend code includes obsolete filters, an exception, a method and an unused alias. |
| [Requests](medium/requests/bugs.patch) | Import cycle, API size, dead code and an unused import |
| [pandas](large/pandas/bugs.patch) | Private code, unused import and a changed sampling signature |
| [CPython](large/cpython/bugs.patch) | Standard library with tests, including an unused explicit lazy import |

## Regression coverage

The original 31 projects keep their **61 labelled problem locations** and
**50 clean controls** in separate totals from all additions. The corpus
table counts only those original labels. The first 0.5.0 run found 59 of 61
and passed 47 of 50 controls. Use `cargo xtask evaluate --strict` to compare
the current checkout against the same inputs.

With all five local snapshots present, the extended run has **171
expectations**. In addition to the original 111 labels it checks five more
problem locations, 16 clean controls, 16 confidence scores with reasons,
21 graph queries and two explanations. A score check can refer to the same
symbol as a clean control. Keep unlabelled results outside the score.

The new [pandas checks](large/pandas/regressions.json) pair two unused methods
with nearby real calls and dynamic lookups. They also contrast two pairs of
nested helpers. In one test the loop calling both helpers is indented inside
the second helper. Only the other test actually enters its loop.
The [CPython checks](large/cpython/regressions.json)
cover the fallback JSON encoder, SQLite dump helpers, ctypes field layout,
object reduction, lazy import resolution, argument parser dispatch and a
nested class read. They also protect a public SSL capability flag.
The SQLite edges check the dump
routine's callees. The clean control and four confidence checks cover the
separate native callback and its propagation. [Requests](medium/requests/regressions.json),
[Pluggy](medium/pluggy/regressions.json) and [Pathspec](medium/pathspec/regressions.json)
also check actual caller or callee sites. Pathspec includes an unused
`cast` import and a separate module that calls its own `cast` binding.
These additions use the existing
edited trees without new patches.

## Restoring third-party inputs

The restore script creates `sample_python/<name>/`
and refuses to replace an existing project directory. Each project tracks
a `source.toml` with its version, source, licence, notices and SHA-256,
and a small `bugs.patch` documenting the manual edits. To restore them, use
Python 3.11+ and the system `patch` command. Supply directories containing
the recorded versions and notices. No network access is required.

```sh
uv run --no-project xtask/evaluation/restore.py requests /path/to/site-packages
uv run --no-project xtask/evaluation/restore.py pandas /path/to/site-packages
uv run --no-project xtask/evaluation/restore.py cpython /path/to/lib/python3.15
```

For an existing uv wheel cache with the matching builds, these paths
reproduced the four edited packages byte-for-byte. The cache layout and wheel
tags can vary. Run only the commands for missing snapshots.

```sh
cache="$(uv cache dir)/wheels-v6/pypi"
uv run --offline --no-cache --no-project xtask/evaluation/restore.py pluggy "$cache/pluggy/1.7.0-py3-none-any"
uv run --offline --no-cache --no-project xtask/evaluation/restore.py pathspec "$cache/pathspec/1.1.1-py3-none-any"
uv run --offline --no-cache --no-project xtask/evaluation/restore.py requests "$cache/requests/2.34.2-py3-none-any"
uv run --offline --no-cache --no-project xtask/evaluation/restore.py pandas "$cache/pandas/3.0.5-cp312-cp312-macosx_11_0_arm64"
```

The standard library snapshot used Homebrew CPython 3.15.3 including its
test suite. The script copies Python sources, stubs and licence notices.
It excludes site-packages from CPython and skips generated sysconfig data.
Installation layouts and downstream patches can change the hash even for
the same version. The script verifies the source hash in a temporary
directory, applies the patch there and renames the result into place. The
input installation and the uv cache remain unchanged.

To add a small fixture, create `xtask/evaluation/<tier>/<name>/source/` with a local
`pymapper.toml` to fix the project root. Hand-label both errors and clean
controls in the adjacent `expected.json`. For third-party projects, put
`source.toml`, `bugs.patch` and `expected.json` in `xtask/evaluation/<tier>/<name>/`.
Use a unique project name across tiers. The manifest tells the runner to
look for `sample_python/<name>/`. Preserve notices and verify the upstream hash.
