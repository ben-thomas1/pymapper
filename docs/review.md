# Verifying a Pymapper finding

Use this workflow for a human review or a coding agent. It needs only the CLI
and the source checkout. The examples use [the demo shop](../tests/shop).

## Establish the scope

```sh
pymapper -C tests/shop analyze --llm
pymapper -C tests/shop check --stats
pymapper -C tests/shop check --select PM4 --llm --stats
pymapper -C tests/shop check --select dependencies --output-format json
```

Start with the defaults and request the relevant preview rules explicitly.
Use `check --select PM406` for module constants or `check --select duplicates`
for clone detection. Use `analyze deps --score` for an installed-package
scorecard. Declaration findings come from `check`.

For a read-only checkout, add `-n` or set a cache directory elsewhere.
`--isolated` ignores project settings and can change the result. Record the
working directory, revision, rule selection, environment, mode and exclusions.
Check warnings and the file count before interpreting an empty result.

## Follow one candidate

```sh
pymapper -C tests/shop explain middleware.pipeline:format_receipt --select PM401
pymapper -C tests/shop analyze callers middleware.pipeline:format_receipt
pymapper -C tests/shop analyze impact middleware.pipeline:format_receipt
pymapper -C tests/shop analyze imports middleware.pipeline
```

For a reported finding, copy its verification command or give `explain` the
finding ID and the same analysis options. Use `--llm` for a grouped review
and `--output-format json` for scripts. The grouped view is capped by default.
Use `--limit 0` for all groups. Resolve JSON paths against `root`. Check
`summary.incomplete`, suppressed findings, baseline counts and the confidence
threshold. Exit 1 normally means that a check found issues. Exit 2 means the
command could not complete successfully.

## Verify before recommending a change

Open the reported location. Search for the qualified name, simple name and
aliases across the repository, including configuration, documentation and
non-Python source. Follow actual bindings and inspect nearby tests.

| Candidate | Evidence to check |
|---|---|
| Unused code or constant | Look for public APIs, value reads, dispatch tables, framework registration, plugins, notebook cells and native consumers. Check every caller of a shared helper independently. |
| Test-only use | Compare the ordinary result with `check --select PM4 --production-only --no-coverage`. Confirm whether tests depend on the API. |
| Unused import | Inspect re-exports, annotations, runtime registration and side effects. |
| Cycle or contract | Read every import in the witness. Check execution timing, package resolution, exemptions and the owning unit. |
| Dependency | Check the manifest, installed provider, extras, markers, command invocations and deployment environment. |
| Duplicate | Compare both source spans and their behaviour. A normalized token match can hide different values or indentation. |
| Complexity or coupling | Read the branches and nested definitions. Verify inferred call targets and decide whether the complexity is intentional. |

Report the path, line, rule, symbol, evidence and recommended action. Separate
confirmed problems, correct but low-priority observations, false positives and
uncertain cases. Explain what would resolve each uncertainty. A missing graph
edge or a high score alone cannot justify a deletion. See [analysis limits](limitations.md).

For a proposed fix, reproduce the original case, keep a nearby working control
and rerun the same command and relevant tests. Keep unrelated edits and
baseline changes separate. The [labelled evaluations](../xtask/evaluation/README.md)
measure the annotated cases only.
