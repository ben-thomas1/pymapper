# Using Pymapper

This tour uses the [demo shop](../tests/shop). It contains deliberate
problems so you can see how a check leads to an investigation. Commands
assume a shell at the root of this repository, with `pymapper` on the PATH.
To install the current checkout with Cargo, run the following once.

```bash
cargo install --path crates/pymapper-cli --locked
```

You can also use `cargo build --release` and run `target/release/pymapper`.
Pymapper reads source files without importing or executing the Python project.

## Start with the default checks

```bash
pymapper -C tests/shop check
```

```text
Architecture  1
  models/order.py
     2:29  imports forbidden repo.order_repo (contract: models are independent of repo)   PM303-e6ff

Complexity  1 function
  services/pricing.py
     6:5   calculate_price  McCabe 14>10 · cognitive 32>15 · nesting 5>4 · params 8>7  PM101-312c +PM102,PM103,PM105

5 findings in 2 files (23 files checked) · architecture 1 · complexity 1 function
```

The check exits 1 because it found problems. Four measurements refer to the
same function, so they share one line. The other finding reports an import
from the persistence layer in a domain model. The shop declares this
boundary in its [pyproject.toml](../tests/shop/pyproject.toml).

```bash
pymapper rule PM303
pymapper -C tests/shop explain PM303-e6ff
pymapper -C tests/shop analyze imports models.order --direction out
```

`rule` describes the general policy. `explain` shows the actual contract,
offending line and other importers. The import query gives both dependencies
of `models.order`, with source locations.

```text
models/order.py:1:25: imports models.base (1 row) def models/base.py
models/order.py:2:29: imports repo.order_repo (1 row) def repo/order_repo.py
imports of models.order (module, models/order.py): 2 out
```

The model calls `next_order_id` in its constructor. Before moving ID allocation
into a service, inspect the reverse dependency too.

```bash
pymapper -C tests/shop analyze cycles
```

```text
repo/order_repo.py:1:26: import cycle (2 modules): repo.order_repo -> models.order -> repo.order_repo [eager witness, 2/2 members in eager cycles · top-level repo/order_repo.py:1:26 · top-level models/order.py:2:29]
1 import cycle
```

Both imports execute at module scope. The witness shows the two import sites.
This query exits 0 because the query succeeded. To make the cycle a diagnostic
with exit code 1, run `pymapper -C tests/shop check --select cycles`.

## Choose how much to check

```bash
pymapper -C tests/shop check --statistics
pymapper -C tests/shop check --preview --statistics
pymapper -C tests/shop check --all --preview --statistics
```

The three runs produce 5, 26 and 28 reportable findings on this demo.
The last run includes two locations of a duplicated block. Default checks
skip the call graph and duplicate detection. A targeted run is useful when
you already know which kind of problem you want to investigate.

```bash
pymapper -C tests/shop check --select cycles --select deadcode
pymapper -C tests/shop check --select cycles,deadcode
pymapper -C tests/shop check --select duplicates
pymapper -C tests/shop explain PM501-f258
```

The first two commands are equivalent. Selecting a group explicitly opts
into its preview rules. Pymapper warns about them when `--preview` is off.
The duplicate report groups `services/invoice.py:1` and
`services/pricing.py:39` into a single pair. The explanation shows the
two copies for comparison. Review the different names, literals and
docstrings before extracting a shared implementation.

## Review a dead-code candidate

```bash
pymapper -C tests/shop check --preview --select deadcode app.py
```

```text
Dead code  1
  app.py
    35:5   function  dead_endpoint  has no detected use                         [preview] PM401-e3b2

Dead-code mode: application ([project.scripts] in pyproject.toml)
1 finding in 1 file (1 file checked) · dead code 1
2 more below confidence 80 (use --confidence 0 to show them)
Filtered to app.py (1 of 23 first-party files); the whole project was analysed.
```

Pymapper loaded all 23 files to look for references. Two other functions in
`app.py` have decorators that could register them with a framework, so they
fall below the default confidence threshold. Try these three commands.

```bash
pymapper -C tests/shop explain PM401-e3b2
pymapper -C tests/shop check app.py --select deadcode --confidence 0
pymapper -C tests/shop check app.py --select deadcode --confidence 0 --preset flask
```

The second command also reports `list_users` and `health_check` at confidence
40. The Flask preset recognises `@app.route`, leaving only `dead_endpoint`.
This fixture has no Flask dependency. In a unit declaring Flask, an imported
Flask app or blueprint also enables route detection automatically. Confirm
the inferred presets with `--stats`. Verify candidates against
framework configuration, callbacks, dynamic references and runtime tests.

A Python cell script can be an entry point even when it lives inside a
package. For example, save this as `pkg/report.py` alongside `pkg/__init__.py`.

```python
# %%
def render():
    print("report")

def old_render():
    pass

# %%
render()
```

In application mode, `pymapper check --select deadcode --mode application`
identifies `old_render` while following the call to `render` from the second
cell. The [CLI guide](cli.md#python-cell-scripts) also covers marimo cells.

## Trace a change across files

```bash
pymapper -C tests/shop analyze --top 1
pymapper -C tests/shop analyze callers create_user
```

The summary shows project size, resolution rates, cycles and hotspots. The
second command finds three callers.

```text
app.py:14:13: app:list_users [certain]
app.py:26:5: app:main [certain]
middleware/pipeline.py:17:12: middleware.pipeline:run_pipeline [certain]
3 callers of services.user_service:create_user (function, services/user_service.py:9)
```

Follow those calls in either direction, estimate which tests and modules a
change might affect, or search for a specific path.

```bash
pymapper -C tests/shop analyze callees services.user_service:create_user
pymapper -C tests/shop analyze impact create_user
pymapper -C tests/shop analyze path app:main repo.user_repo:save_user
```

```text
app.py:26:5: app:main -> services.user_service:create_user [certain]
services/user_service.py:18:5: services.user_service:create_user -> repo.user_repo:save_user [certain]
call path from app:main (function, app.py:24) to repo.user_repo:save_user (function, repo/user_repo.py:1): 2 edges, least sure certain
```

Try `analyze callers Order.total` with and without `--edges likely`.
The default finds four possible callers. The stricter query finds zero.
The calls still exist in the Python files, but Pymapper cannot establish
their receiver types confidently. See [query options](cli.md#query-subcommands).

## Apply the workflow to your own project

Run these commands at the project's root.

```bash
pymapper check --show-settings
pymapper check --show-files
pymapper analyze --llm
pymapper check --llm
pymapper check --select dependencies
pymapper analyze deps --score
```

The first two commands help confirm the root and loaded files. The agent
reports give an overview and suggested follow-ups. Dependency checks
compare imports with declarations. `analyze deps --score` additionally
loads installed source and computes usage and quality metrics.
See the [dependency guide](deps.md).

To add cycle checks to the stable defaults, change a metric threshold,
and ignore a specific rule in one directory, place these settings in
`pyproject.toml`.

```toml
[tool.pymapper.rules]
extend-select = ["cycles"]
per-file-ignores = { "legacy/" = ["PM101"] }

[tool.pymapper.thresholds]
max-mccabe = 12
```

Use `pymapper config thresholds.max-mccabe` to inspect that option or
`pymapper config --template` for every key. To try a different threshold
for one run, use `pymapper check --config 'thresholds.max-mccabe = 14'`.

### CI and scripts

```bash
pymapper check --output-format github
pymapper check --output-format json -o report.json
pymapper check --statistics --output-format json
```

A check returns 0 when no reportable findings remain, 1 for findings and
2 for an error. Inspect warnings and JSON `summary.incomplete` to distinguish
a complete scan from a partial result. Include
`--exit-zero` for an informational report. For a project with existing
violations, [record a baseline](cli.md#suppressions-per-file-ignores-baselines)
and check for new findings. Use the same rules and scope for both runs.

For a local edit loop run `pymapper check --watch`. Editors can use
[`pymapper server`](cli.md#editor-diagnostics) for diagnostics on save.
See [Verifying a finding](review.md) before removing code. To measure a large
project, compare `pymapper check --no-cache --stats` with two runs of
`pymapper check --stats`. Check the file count, cache hits, phase timings
and peak memory before comparing runs.
