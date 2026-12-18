//! Repository layout invariants that later steps rely on.

use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask has a parent dir").to_path_buf()
}

#[test]
fn toolchain_is_pinned_to_an_exact_stable_version() {
    let text = fs::read_to_string(repo_root().join("rust-toolchain.toml")).expect("rust-toolchain.toml");
    let channel = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("channel"))
        .and_then(|rest| rest.trim().strip_prefix('='))
        .map(|v| v.trim().trim_matches('"'))
        .expect("channel key");
    let parts: Vec<&str> = channel.split('.').collect();
    assert_eq!(parts.len(), 3, "channel must be an exact x.y.z version, got {channel:?}");
    for p in parts {
        assert!(!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()), "bad channel {channel:?}");
    }
}

#[test]
fn design_doc_is_present() {
    let text = fs::read_to_string(repo_root().join("docs/design.md")).expect("docs/design.md");
    assert!(text.starts_with("# pymapper rewrite - design (source of truth)"));
    for section in ["## Goals", "## Dependency policy", "## Performance rules", "## Front end", "## GUI"] {
        assert!(text.contains(section), "design.md missing {section}");
    }
}

#[test]
fn shared_inputs_keep_evaluations_separate() {
    let root = repo_root().join("tests");
    let mut dirs = Vec::new();
    for entry in fs::read_dir(&root).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() && !entry.file_name().as_encoded_bytes().starts_with(b".") {
            dirs.push(entry.file_name());
        }
    }
    dirs.sort();
    assert_eq!(dirs, ["imports", "shop", "syntax"]);
    for file in ["imports/a.py", "syntax/inheritance.py", "shop/pyproject.toml", "shop/app.py"] {
        assert!(root.join(file).is_file(), "missing test input {file}");
    }
}
