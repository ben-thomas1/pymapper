# Evaluating Pymapper

Run these from the repository root. The runner builds the release CLI once,
checks each fixture in a fresh process with caching disabled and reads its JSON.
It never executes the fixture's Python code.

```sh
cargo xtask evaluate                         # all locally available projects
cargo xtask evaluate small                   # focused examples
cargo xtask evaluate workspace               # a single named project
cargo xtask evaluate requests --strict       # fail on a missed or incorrect label
cargo xtask evaluate --bin target/release/pymapper
```

Each project has a `source/` directory and an [expected.json](small/unused/expected.json)
file outside the scan. This keeps test annotations out of config evidence.
Each label gives the rule, relative path, line, qualified symbol (or null),
expected result and a reason. Read the label before changing an expectation.
The source location refers to the edited copy. Both locations of a duplicate
pair count separately.

## Scoring

Only the rules named by the project's labels run, at the default confidence
threshold. Each positive label must match a finding at that location.
A clean control fails if a matching finding appears. For third-party projects
the runner also checks `pristine/` and subtracts existing finding IDs before
counting new problems. New findings without labels stay unclassified.
These measurements describe a small set of deliberate edits. Measuring
overall precision would require reviewing the unclassified and original findings.

A normal run reports misses and false positives and exits 0. Add `--strict`
to return 1 for either kind of disagreement. Runner errors, malformed inputs,
and requests for an unavailable snapshot return 2. An untargeted run names
any unavailable third-party snapshots and skips them. Reported per-project
times cover the modified CLI run and reading the JSON. Use `check --stats`
for phase timings.

## Cases

| Project | What to inspect |
|---|---|
| [unused](small/unused/expected.json) | An uncalled function beside an entry-point call |
| [callback](small/callback/expected.json) | A live callback also referenced by dead code |
| [duplicates](small/duplicates/expected.json) | Both locations of the same computation |
| [inheritance](small/inheritance/expected.json) | An unused method, unused class and a super call |
| [lazy](small/lazy/expected.json) | Unused and referenced Python 3.15 lazy imports |
| [layers](small/layers/expected.json) | An indirect dependency between independent siblings |
| [protocol](small/protocol/expected.json) | Structural typing and a method called via a protocol |
| [registry](small/registry/expected.json) | A decorator-based callback registry |
| [test_guard](small/test_guard/expected.json) | A library with an executable test module |
| [application](medium/application/expected.json) | Script entry point, cycle, contract, obsolete code and dependencies |
| [library](medium/library/expected.json) | Public re-exports, unused private helpers and imports |
| [workspace](medium/workspace/expected.json) | Two packages, shared code and a dependency in the wrong package |
| [Requests 2.34.2](medium/requests/expected.json) | Import cycle, API size, dead code and unused import |
| [CPython 3.15.3](large/cpython/expected.json) | Standard library with tests, including a lazy import |
| [pandas 3.0.5](large/pandas/expected.json) | Private code, an unused import and a changed signature |

The initial 0.5.0 run with all snapshots found **34 of 35** labelled problem
locations. **17 of 20** clean controls stayed clean. The missed sibling
violation and three false positives reproduce [F14](../../ISSUES.md#f14-transitive-sibling-independence-violations-are-missed),
[F3](../../ISSUES.md#f3-functions-and-classes-used-as-values-are-not-references)
and [F1](../../ISSUES.md#f1-auto-mode-flips-libraries-to-application-mode).
The expected labels describe the intended behaviour, so the full strict run
currently exits 1.

## Restoring third-party inputs

The editable source copies are local and ignored by Git. Each project tracks
a `source.toml` with its version, source, licence, notices and SHA-256,
and a small `bugs.patch` documenting the manual edits. To restore them, use
Python 3.11+ and the system `patch` command. Supply directories containing
the recorded versions and notices. No network access is required.

```sh
uv run --no-project tests/evaluation/restore.py requests /path/to/site-packages
uv run --no-project tests/evaluation/restore.py pandas /path/to/site-packages
uv run --no-project tests/evaluation/restore.py cpython /path/to/lib/python3.15
```

The recorded snapshots used installed Requests and pandas packages on
Python 3.12, and a Homebrew CPython 3.15.3 standard library including its
test suite. The script copies Python sources, stubs and licence notices.
It excludes site-packages from CPython and skips generated sysconfig data.
Installation layouts and downstream patches can change the hash even for
the same version. The script verifies the original tree before applying the
patch to a separate copy and refuses to overwrite existing copies.

To add a project, create `<tier>/<name>/source/` with a local
`pymapper.toml` to fix the project root. Hand-label both errors and clean
controls in the adjacent `expected.json`. For third-party projects, keep the
two source trees ignored, preserve notices and record the pristine source
hash and reproducible patch. Confirm the controls by reading the source.
