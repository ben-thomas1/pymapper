# pymapper

Pymapper checks whole Python projects and helps you trace dependencies across files.
It reads Python source through 3.15, including explicit lazy imports, without importing
your project. The CLI ships as a single Rust executable.

Use `check` to enforce architecture contracts, audit dependencies and find complexity
hotspots. Use `analyze` to explore calls and imports. Preview checks cover import cycles,
dead code and duplication. The [rule reference](docs/rules.md) lists known limitations.

Upgrading from 0.4? See the [command migration table](docs/cli.md#upgrading-from-04).

## Install

Pymapper is a standalone executable with no Python dependency. From the
repository root, use Make and the Rust toolchain pinned in `rust-toolchain.toml`.

```sh
make install
~/.local/bin/pymapper --version
```

`make install` builds the locked release and copies it to `~/.local/bin/pymapper`.
Use `make uninstall` to remove it. To choose a different location, pass the
same `PREFIX` to both commands, for example `make install PREFIX=/usr/local`.

Without Make, run `cargo build --release --locked` and use `target/release/pymapper`.

## Usage

```bash
pymapper check
pymapper check --all                         # all stable rules
pymapper check --preview                     # default stable and preview rules
pymapper check --all --preview               # every rule, including duplicates
pymapper check --select cycles --select deadcode
pymapper check --select dependencies,duplicates
pymapper check --extend-select PM401 --ignore PM107
pymapper check src --output-format json
pymapper check --llm                         # compact report for agents
pymapper check -w                            # recheck on saved edits
pymapper server                              # editor diagnostics over LSP stdio
pymapper check --statistics                  # counts by rule
pymapper check --stats                       # phase timings and memory on stderr
pymapper check --show-settings
pymapper rule --all
pymapper rule PM401
pymapper config thresholds.max-mccabe
```

Specific selectors opt into their preview rules. `--select` replaces the default set.
Use `--extend-select` to add checks. The same selectors work in TOML. A default run
skips call resolution, dead-code evidence and duplicate matching. Dependency checks use
installed metadata. To load third-party or standard library code too, pass
`--include-deps` or `--include-stdlib`.

Checks normally exit **0** when no findings meet the threshold, **1** for
findings and **2** for a usage or fatal error. Warnings and JSON
`summary.incomplete` identify partial results. `--output-format` accepts `human`, `concise`, `llm`, `json`, `github` and `sarif`.
Use `-o FILE` to write a report. See the [command reference](docs/cli.md) for
baselines, filters, watch mode, [editor setup](docs/cli.md#editor-diagnostics) and CI options.

### Try the demo

From this checkout, run the following commands against the [demo shop](tests/shop).

```bash
pymapper -C tests/shop check
pymapper -C tests/shop explain PM303-e6ff
pymapper -C tests/shop analyze
pymapper -C tests/shop analyze callers create_user
pymapper -C tests/shop analyze path app:main services.pricing:calculate_price
```

The first command reports five findings on two lines. The shop's models import the
persistence layer in violation of a configured contract, and one function exceeds
four complexity limits. The [guided tour](docs/usage.md) walks through the evidence.

### Explore a project

```bash
pymapper analyze --llm
pymapper analyze imports app.billing
pymapper analyze callers User.save --edges likely
pymapper analyze callees app:main --depth 2
pymapper analyze impact User
pymapper analyze path app.cli app.db --imports
pymapper analyze cycles
pymapper analyze deps --score
```

The summary reports how many calls the analyser could resolve. A zero caller count
can miss callbacks, dynamic dispatch and native callers. Check source and runtime
evidence before deleting code. See [known limitations](docs/limitations.md)
and [how to verify a finding](docs/review.md).

## Configuration

Put settings directly in `pymapper.toml` or under `[tool.pymapper]` in `pyproject.toml`.
Pymapper walks up from the first path or the working directory and uses the nearest
configuration. In the same directory, `pymapper.toml` wins. Inline `--config 'KEY = VALUE'`
overrides file settings, and typed flags take priority over both. Unknown keys produce
an error with the file, line and column.

A discovered config sets the project root to its own directory. An explicit
`--config FILE` supplies settings relative to the target project root.
Without a discovered config,
Pymapper searches for a uv workspace, Git root or Python project. Nested
projects supply import roots and choose their dead-code modes independently.
Use `-C DIR` to change working directory before discovery. Check
`--show-files` when combining a custom config with positional paths.
Explicit paths such as `pymapper check sample_python` override Git ignore
rules for the named targets. Ignore rules still apply inside those directories.
See [project discovery](docs/cli.md#project-root) for details.

```toml
[tool.pymapper]
paths = ["src", "tests"]
extend-exclude = ["migrations"]
mode = "application"                 # dead code: auto | application | library
presets = ["pytest", "fastapi"]      # framework entrypoints
min-confidence = 80
preview = true
output-format = "human"              # human | llm | concise | json | sarif | github
group-by = "category"                # human output: category | file
color = "auto"                       # human output: auto | always | never (NO_COLOR honoured)
limit = 50                           # llm output: items shown (0 = all)

[tool.pymapper.rules]
extend-select = ["duplicates"]
ignore = ["PM107"]
per-file-ignores = { "tests/" = ["PM4"] }

[tool.pymapper.thresholds]
max-mccabe = 12

[tool.pymapper.analysis]
include-tests-in-metrics = false     # PM1xx / PM2xx / PM5xx skip test code by default
production-only = false              # PM4xx counts calls and other uses from tests by default

[[tool.pymapper.contracts]]
name = "architecture"
kind = "layers"
layers = ["app.api", "app.services", "app.db"]
```

Every option, its default and its cost: `pymapper config --template`
([`pymapper.toml.template`](pymapper.toml.template)).

### Choosing a dead-code mode

- `library` protects public APIs. A public definition omitted from a public module's
  `__all__` can still be imported explicitly and scores at most 70 on that evidence.
- `application` follows entry points, including scripts, main guards, tests and
  configured framework hooks.
- `auto` (default) chooses per project unit. Standalone scripts and package
  launchers suggest applications. A library can publish a public package API
  and still ship a CLI. Demo and test guards stay live without changing the
  entire unit's mode. Inspect the deciding files with `check --select deadcode --stats`.

Use [`unit-modes`](docs/cli.md#choosing-the-mode-of-a-workspace-member) to override
individual workspace members by exact project-relative directory. Force one
mode for every unit with `--mode application|library` or `mode = "..."`. An
application-mode unit with no entry point at all gets a warning, since everything in it would
look unused. Functions a framework loads by name from non-Python configuration (YAML tool
lists, plugin registries) are found through config-file evidence (`analysis.config-evidence`,
on by default): `*.yaml`, `*.yml`, `*.toml`, `*.json`, `*.cfg` and `*.ini` files of the
first-party walk (gitignore and excludes apply; files over 1 MiB, lockfiles, pymapper /
coverage.py JSON reports and the configured `analysis.coverage` report are skipped) are
tokenized once and cached. A full dotted path
(`pkg.mod.func`, `pkg.mod:Class`) keeps a definition or module; a bare name lowers the
confidence to 50 (10 when the file also names the module). Cost: one read per config file on a
cold cache (a few ms for hundreds of files), a stat per file when warm. Rules you know better
can still be declared:

```toml
[tool.pymapper.entrypoints]
names = ["app.plugins.tools:*"]   # every definition of that module is an entry point
# names = ["app.plugins.tools"]   # the same: a dotted name without `:` means `module:*`
```

A user entrypoint pattern (`decorators`, `bases`, `members`, `names`) that matches nothing in the project
gets one warning after the dead-code pass, so a typo does not silently keep code "dead".

Put `# pymapper: ignore[PM401]`, `ignore[PM4]` or a bare `# pymapper: ignore` on
the reported line. Malformed codes (`ignore[E501]`, `ignore[pm405]`), unknown
codes (`PM999`) and empty lists (`ignore[]`) get a `path:line` warning and suppress nothing.

`# noqa` and `# noqa: F401` on an import suppress PM405. A leading
`# ruff: noqa: F401` or `# flake8: noqa` covers imports throughout the file.
[Generated code](docs/cli.md#suppressions-per-file-ignores-baselines) still supplies
evidence about the code it imports or calls.

## Rules

| range | category | rules |
|-------|----------|-------|
| PM1xx | complexity and size | McCabe (exactly ruff C901), cognitive complexity, nesting, function / module length, parameters, maintainability index |
| PM2xx | coupling | fan-out, distance from the main sequence, god modules, god classes |
| PM3xx | import cycles and layering | import cycles, layer / forbidden / independence contracts |
| PM4xx | dead code | unused functions, classes, methods, modules, imports and opt-in module constants (PM406) |
| PM5xx | duplication | similar code blocks within and across files |
| PM6xx | dependencies | undeclared / unused / private / transitive dependencies |

Each rule's explanation, thresholds, cost class and confidence model:
[`docs/rules.md`](docs/rules.md).

Metric rules (PM1xx, PM2xx) and duplication (PM5xx) skip [test code](docs/rules.md#test-code)
by default, including `integration_tests/`. Set `analysis.include-tests-in-metrics = true`
to include it. A resolved call from a reachable test keeps its target live.
Run `pymapper check --select PM4 --production-only` to review production uses separately.
Tests still participate in cycle checks and project queries.

Function and module lengths (PM104, PM107) do not count docstrings. JSON output carries
structured fields (`id`, `fix`, `end_line`, `value` / `threshold`, the cycle's members, the other
copy of a duplicate): see [`docs/cli.md`](docs/cli.md#output-formats).

The dead-code score measures evidence of use. A high score can still miss
a runtime caller. Verify candidates before deleting anything. `check` hides
findings below `min-confidence`, which defaults to 80. Use `--confidence 0`
to inspect lower-scoring candidates, including test-only references.

If you have a coverage.py JSON report, try
`pymapper check --select deadcode --coverage coverage.json`. Executed function
bodies count as live, and unexecuted functions with weak evidence may move above
the reporting threshold. Generate a report with `coverage run -m pytest && coverage json`.

## Performance

On a 14-core Apple M4 Pro, the default check took **247 ms with caching
disabled and 84 ms warm** across 2.71 million lines of Python standard
library source. A 1.31-million-line Torch wheel took 159 ms and 82 ms.
Four copies of the standard library corpus (10.85 million lines) took
945 ms and 226 ms. These are median end-to-end measurements with a warm
OS filesystem cache. See the [comparison and preview costs](docs/benchmarks.md#correctness-branch).

The loader streams files into compact fact tables and interns names across modules.
Pymapper stores first-party facts per file, third-party facts per distribution and
standard library facts per interpreter in `.pymapper_cache`. A change in
the stored data format invalidates older caches. The default check skips
call and liveness facts. Analyses that need those facts use a separate cache entry.

Measure your own project with `pymapper check --stats`. Repeat for warm-cache
results or use `-n` to bypass the cache. `--threads N` limits parallel workers.
See [benchmarks](docs/benchmarks.md) for measurements and methodology.

## Layout

```
crates/pymapper-core   library (all analysis)
crates/pymapper-cli    the `pymapper` binary
crates/pymapper-gui    the `pymapper-gui` binary (native GUI; see docs/gui.md)
xtask                  dev tooling: cargo xtask bench | evaluate | diff-ruff | fuzz
xtask/evaluation       optional accuracy cases, labels and restoration recipes
sample_python          local third-party snapshots, ignored by Git
tests                  small shared Python inputs for Cargo tests
docs/design.md         design document (source of truth)
docs/cli.md            `pymapper check`, `explain` and query subcommand reference
docs/usage.md          guided tour with real output
docs/rules.md          rule reference (generated)
```

## Development

```
cargo build --release          # target/release/pymapper
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --profile profiling   # release + line tables, for sampling profilers
```

[Evaluate known findings](xtask/evaluation/README.md) with `cargo xtask evaluate`.
These cases run separately from `cargo test`. The small examples work in a fresh checkout. [Restore public packages](xtask/evaluation/README.md#restoring-third-party-inputs)
under `sample_python/<name>/`. Each project has one edited copy scored against the labelled locations.

Benchmarks (time per phase and peak RSS): `cargo xtask bench`, see
[`docs/benchmarks.md`](docs/benchmarks.md). Fuzzing (stable-Rust mutation fuzzer for the
lexer/parser): `cargo xtask fuzz`, see [`docs/fuzz.md`](docs/fuzz.md). GUI (not a default
member): `cargo build --release -p pymapper-gui`, see [`docs/gui.md`](docs/gui.md).

## Licence

MIT, see [`LICENSE`](LICENSE).
