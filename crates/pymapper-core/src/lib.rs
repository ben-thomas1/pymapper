//! pymapper core library: whole-program analysis of Python codebases.
//!
//! See `docs/design.md` at the repository root for the design (source of truth).

pub mod analysis;
pub mod arena;
pub mod cache;
pub mod config;
pub mod deps;
pub mod extract;
pub mod graph;
pub mod incremental;
pub mod index;
pub mod intern;
mod jsonread;
pub mod layout;
pub mod lex;
pub mod output;
pub mod query;
pub mod reach;
pub mod resolve;
pub mod roots;
pub mod rollup;
pub mod rules;
pub mod timing;
pub mod walk;
pub mod watch;

#[cfg(test)]
fn test_stdlib() -> Option<std::path::PathBuf> {
    let root = std::env::var_os("PYMAPPER_STDLIB")
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sample_python/cpython"));
    if !root.is_dir() {
        eprintln!("skipping stdlib test, set PYMAPPER_STDLIB to a Python standard library");
        return None;
    }
    Some(root)
}
