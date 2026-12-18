# pymapper rewrite - design (source of truth)

## Goals
1. One CLI ("pymapper") that agents and humans use to find problems in Python codebases, run in workflows like pytest/ruff/ty: ruff-style output, rule codes, config, suppressions, baselines, exit codes.
2. A native GUI ("pymapper-gui", macOS Metal + Linux Wayland/Vulkan, NO web) to SEE packages/modules/symbols, the links between them, and quality metrics, with semantic zoom.
3. ULTRA performance on compute time AND memory is a first-class requirement. Target: millions of LOC. Features that are too slow get gated behind config/flags with documented cost.
4. Optional (toggle) analysis of the venv (third-party) and stdlib, linking first-party code to them and scoring them (less prominently than first-party).
5. Focus on whole-program analyses ruff/ty cannot do (they are per-file): import cycles, layering contracts, cross-module dead code, duplication, coupling/instability, dependency hygiene; complexity as metrics.

## Measured baseline (old code, 14-core Mac)
- tree-sitter: 143 MB/s on 14 cores (22 MB/s/core). ruff parser: 1.8 GB/s (217 MB/s/core). Rough hand tokenizer: 8.4 GB/s (842 MB/s/core).
- Venv corpus: 52k .py files, 620 MB, 16M LOC. Sequential walk 3.2s (2.7 GB dir), parallel read 1.5s warm.
- Old v2 scan of stdlib (437k LOC): 13.3s single-threaded, dominated by malloc/format in linear-scan resolution.

## Crates
- crates/pymapper-core  : library. Modules: lex, extract (parser + facts + metrics), intern, arena, walk (+ gitignore), roots, index, cache, resolve, graph, rollup, reach, incremental, watch (own FSEvents / inotify watcher), config, rules, analysis/{hotspot,coupling,cycles,layers,deadcode,dupes}, output, query, deps.
- crates/pymapper-cli   : "pymapper" binary.
- crates/pymapper-gui   : "pymapper-gui" binary (created in P7). The CLI must not depend on GPU crates.
- xtask                 : dev tooling only (bench, diff-ruff, fuzz). Never shipped.
- tests/                : Shared Python inputs for Cargo tests (syntax, imports, shop).
- xtask/evaluation/     : Optional accuracy cases and restoration recipes.

## Dependency policy (write our own by default)
OWN: lexer, parser, interner, hasher (Fx-style), arena, walker, gitignore matcher, cache format (no serde), graph algorithms, HLL sketches, layout, file watching.
ALLOWED: rayon, clap and serde_json (CLI only), toml (config parsing only), unicode-normalization (NFKC for Python identifiers), thiserror (core lib errors), anyhow (binaries/xtask), libc (mmap / getrusage / FSEvents+inotify FFI), GUI: winit, wgpu, egui, egui-wgpu, egui-winit, glyphon, pollster. xtask may use ruff_python_parser/ruff_python_ast (git dep), serde_json, and dev conveniences. Anything else needs a very strong written justification in the PR summary and the reviewer must approve it explicitly.

The editor server uses the workspace's existing `serde_json` version for
[LSP 3.17](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/)
JSON-RPC messages. These include nested, client-defined capabilities, escaped
file URIs and string or integer request IDs. A shared, well-tested codec avoids
a second implementation of that protocol's value model. The dependency adds
no packages to the lockfile. The analysis library and existing report writers
retain their streaming paths. The CLI only invokes the codec for `server`.

## Toolchain
Pinned STABLE Rust only (rust-toolchain.toml). No nightly, no #![feature]. SIMD via std::arch with scalar fallback and only where profiling justifies it.

## Performance rules (enforced in review)
- No per-symbol String. Strings are interned u32 ids. Struct-of-arrays tables. Files referenced by FileId + byte span.
- Sources are NEVER retained after extraction (streaming read -> extract -> drop). GUI source view re-reads spans.
- Per-thread bump arenas, lock-free merge by concatenation + id remap.
- No quadratic passes in defaults. Every analysis declares a cost class (O(n), O(V+E), expensive) and expensive ones are gated.
- Reachability via SCC condensation + HyperLogLog sketches in reverse topological order; exact mode behind a flag.
- Avoid allocation in hot loops; no format! in hot paths; reuse buffers.
- Report time and peak RSS for hot-path changes with `cargo xtask bench` on the shared tests, stdlib and venv corpora (see [benchmarks](benchmarks.md)).

## Front end
- Pull lexer over &[u8] (never requires UTF-8; raw spelling and byte spans preserved, recoverable non-UTF-8). Token = {kind: u8, start: u32, len: u32} (12 bytes). INDENT/DEDENT stack, implicit bracket joining, backslash continuation, BOM, all string prefixes incl. t-strings (3.14), triple quotes, PEP 701 f/t-string nesting via inline mode stack, all numeric forms, longest-match operators. Records "# pymapper: ignore[CODE,...]" comments and ruff-style "# noqa[: CODES]" (only F401 is honoured, as PM405). Cheap checkpoint/restore (pos, bracket depth, fstring mode stack; indent stack is invariant within a logical line).
- The parser uses a four-slot token ring for lookahead, with lexer checkpoints for unbounded scans such as the `match` soft keyword. Recursive descent handles statements and blocks. The expression scanner tracks brackets, context and postfix chains (`a.b.c()`, `self.x()`, `super().m()`, unknown receivers after a subscript or call). Errors produce diagnostics and parsing resumes at the next statement. The grammar target is Python 3.15, including unpacking in comprehensions. Python 2 remains unsupported. First-party Jupyter notebooks supply virtual Python source in document order. Stubs supply symbol shapes.
- Python 3.15's `lazy` is a soft keyword only before `import` or `from` at the start of a simple statement. Explicit lazy imports have a flag in the existing fact row. Resolution combines this with local imports for the graph's lazy flag. Runtime lazy-loading overrides are outside the static analysis.
- FileFacts (SoA, per-thread arena): defs (kind, name, parent, line/byte span, decorators, bases, params, flags async/property/static/classmethod/overload/private, metrics), imports (scope, dotted module, name, alias, level, line, flags star/TYPE_CHECKING/try-ImportError/conditional), calls (scope, name chain slice, receiver kind, line/col), bindings (x = Foo(...) hints, module-level names, __all__ contents, global/nonlocal), evidence hashes (attribute names, identifier-like string literals), <module> pseudo-scope, __main__ guard flag, suppressions, diagnostics.

Semantic name keys use Unicode NFKC, as required by Python. The core reuses the
workspace's locked `unicode-normalization` crate. Maintaining compatibility tables
and canonical ordering in this project would duplicate the Unicode database.
ASCII keys are borrowed and bypass the normalizer. Runtime strings retain their spelling.

## Metric definitions
- McCabe: EXACTLY ruff C901 / PyCQA mccabe: statement-only. +1 per if, elif, for, while, except handler, try-else, nested def (nested def body counted into parent), +1 per match case minus 1 if last case is irrefutable and unguarded. NOT counted: boolean ops, ternaries, comprehensions, with, assert. Function base is 1. Each nested function also gets its own score.
- Cognitive: SonarSource spec. Nesting-weighted (+1 + nesting): if, ternary, match, for, while, except. Flat +1: elif, else. Boolean operator sequences: +1 per run of like operators. +1 for direct recursion. Nesting increments inside nested functions/lambdas and their complexity counts toward the parent. try/finally/with add nothing.
- Nesting depth, LOC (inclusive span), Halstead (operators/operands from tokens), MI = clamp((171 - 5.2 ln V - 0.23 CC - 16.2 ln LOC) * 100/171, 0, 100).

## Loading / index
- Own parallel walker + gitignore matcher; no symlink following; diagnostics instead of aborts.
- Import roots: pyproject, src layout, namespace packages, venv (pyvenv.cfg, site-packages, .pth incl. editable installs), stdlib per interpreter version, dist-info -> distribution (RECORD, top_level.txt). Origin tag: first-party / third-party / stdlib. Toggles for deps and stdlib.
- Index: stable qualified IDs (pkg.mod:Class.method) - NOT byte offsets. Pre-order hierarchy distribution -> package -> module -> class -> function with subtree ranges (O(1) ancestor-at-depth and is-descendant).
- Cache segments use a versioned, checksummed format with atomic writes.
  First-party sources use the path, size, file identity and timestamps, with a
  content hash fallback. Import-only checks have separate segments so they
  cannot feed incomplete facts to a query. A validated site snapshot caches
  distribution metadata. Installed sources are trusted per distribution
  (name, version and RECORD hash) or per standard library install.

## Semantics
- Import resolution: absolute/relative, re-exports via __init__, __all__, star imports, TYPE_CHECKING (type-only edges), unresolved third-party attributed to distribution.
- Call resolution (parallel per file, read-only index): lexical scopes, builtins table, self/cls/super(), proper C3 MRO, instantiation -> __init__, local construction hints, unique-method-name fallback (possible), override liveness. Each edge: confidence (certain/likely/possible/unresolved) + reason code enum.
- Graph: CSR forward+reverse, iterative Tarjan SCC, condensed DAG, module-level import and call graphs.
- Rollups at any hierarchy level: call-site count, distinct pairs, import flag, worst confidence. Bottom-up aggregates: LOC, sum/max CC, finding counts, score.
- Incremental API: changed files -> re-extract -> patch index -> re-resolve dependants via reverse import graph -> index diff.

## Checks / CLI
- The closest configuration supplies the project root. In one directory, prefer `pymapper.toml`, then `[tool.pymapper]` in `pyproject.toml`. The [template](../pymapper.toml.template) documents defaults, costs and framework presets. Global `-C` changes directory before discovery. `--config FILE` selects a file, and repeated `--config 'KEY = VALUE'` options override individual settings.
- The registry defines codes, groups, severity, confidence, thresholds, cost and preview status. `check` enables stable defaults. `--preview` includes default preview rules. `--all` includes optional stable rules. Specific selections enable the requested analyses directly. The default check skips call resolution, dead-code evidence and duplicate fingerprints.
- Dead code: (a) builtins, <module> caller, __main__ guard, __all__/re-exports, instantiation -> __init__, dunder/protocol methods; (b) override liveness; (c) reachability from roots instead of fan-in; (d) declarative entrypoint rules (decorator globs, base classes, [project.scripts], entry_points.txt) + presets; (e) library vs application mode; (f) name-reference fallback via evidence hashes; (g) per-finding confidence score; (h, P6) coverage json evidence; (i) suppressions/baseline/whitelist. check gates on confidence >= threshold (default ~80).
- Output: concise "path:line:col: CODE message", json, sarif, github. Exit 0 clean / 1 findings / 2 usage or fatal error. Graceful on closed stdout (EPIPE). Baselines by stable id. (Since 0.4.0 the default is a grouped `human` format, with `llm`, stable finding ids and `pymapper explain` added; concise is kept unchanged. See [`cli.md`](cli.md#output-formats).)
- `pymapper analyze` summarises the project. Its subcommands query callers, callees, impact, paths, imports, cycles and dependency usage. The GUI shares the core query API.
- `pymapper analyze deps --score` grades installed packages. Grades have no effect on check results. `pymapper check --select dependencies` checks declarations, import visibility and transitive usage together with the ordinary reporting pipeline.

## GUI
- winit + wgpu own instanced renderer for the canvas (rects, rounded rects, lines/curves as instanced quads, glyph atlas text, camera transform in shader, spatial grid culling/hit test, label LOD), egui only for panels. Render on demand (zero idle CPU). Layout on background thread.
- Primary "code map": deterministic squarified treemap sized by LOC (stable geography), hierarchical edge bundling, semantic zoom switching rollup level, selectable node size/colour/edge-weight metrics (call sites, distinct pairs, LOC reached, API surface used, complexity-weighted). Third-party/stdlib in a muted region.
- Interaction: hover neighbourhood, select/focus, search-jump, path A->B, overlays (cycles, layer violations, findings, confidence filter), source pane. Secondary: force-directed (Barnes-Hut, own quadtree), dependency matrix, N-hop focus. Watch mode via own FSEvents/inotify layer + incremental API.
