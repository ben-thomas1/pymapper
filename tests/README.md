# Shared inputs for Cargo tests

| Directory | Purpose |
|---|---|
| [syntax](syntax/) | Single-file cases for the lexer, parser and metrics |
| [imports](imports/) | Four modules for import resolution and aliases |
| [shop](shop/) | One project shared by the analyser, CLI output tests and GUI |

Keep a case inline in its Rust test when only that test needs it. Put shared
Python inputs here. Extracted facts live in
[`crates/pymapper-core/tests/facts_corpus`](../crates/pymapper-core/tests/facts_corpus/)
and CLI output expectations in
[`crates/pymapper-cli/tests/golden`](../crates/pymapper-cli/tests/golden/).

Run `cargo test` for the core and CLI, or `cargo test --workspace` to include
the GUI and development tools. Both work without downloaded sample projects.
The [labelled evaluation suite](../xtask/evaluation/README.md) runs separately
with `cargo xtask evaluate`.
