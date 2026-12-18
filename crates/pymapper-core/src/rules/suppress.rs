//! Inline suppressions: `# pymapper: ignore[PM101, PM4]` comments (design: Front end, "Records
//! `# pymapper: ignore[CODE,...]` comments").
//!
//! The lexer finds the directives and hands over the raw code list (the bytes between `[` and
//! `]`, or nothing for a bare `# pymapper: ignore`) with byte offsets; extraction maps the
//! offset to a line and calls [`parse_codes`], so only `(line, selector)` pairs outlive the
//! source. The loader collects every file's entries into one [`Suppressions`] table.
//!
//! Semantics (as ruff's `noqa`): a directive suppresses findings reported on the line it is on.
//! Codes are rule selectors, so `PM4` suppresses every dead-code rule and `ALL` (or a bare
//! `ignore`) every rule. A finding is reported on its definition's `def` / `class` line, its
//! import's line, or line 1 for module-level findings.
//!
//! Ruff's `# noqa` is honoured for one rule only: a bare `# noqa` or one listing F401 (unused
//! import) suppresses PM405 on its line ([`noqa_f401`]); other ruff codes suppress nothing.
//! Header directives use the reserved line zero for file-wide selectors.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use crate::config::RuleSelector;
use crate::extract::facts::sup_kind;
use crate::index::Index;

use super::{FileId, Rule};

/// One suppression: findings on `line` whose rule matches `selector` are not reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SuppressionEntry {
    /// 1-based line of the directive, or zero for the entire file.
    pub line: u32,
    /// Suppressed rules.
    pub selector: RuleSelector,
}

/// Why a code in a directive was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BadCodeKind {
    /// An invalid selector (e.g. `E501`, `pm101`), or an empty
    /// list (`ignore[]`).
    Malformed,
    /// Well-formed but selects no registered rule (e.g. `PM999`). It is still recorded.
    Unknown,
}

/// A rejected code; offsets are relative to the code-list text passed to [`parse_codes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BadCode {
    /// Byte offset of the code in the list.
    pub start: u32,
    /// Byte length of the code (0 for an empty list).
    pub len: u32,
    /// What is wrong.
    pub kind: BadCodeKind,
}

/// Parses one directive on `line`. `codes` is the text between the brackets, or `None` for a
/// bare `ignore` (suppresses every rule). Codes are comma-separated selectors; spaces and tabs
/// around them and empty entries (`PM101,`) are ignored. Valid selectors are appended to `out`;
/// malformed ones are reported to `bad` and dropped, unknown ones reported and kept.
pub fn parse_codes(line: u32, codes: Option<&[u8]>, out: &mut Vec<SuppressionEntry>, mut bad: impl FnMut(BadCode)) {
    let Some(list) = codes else {
        out.push(SuppressionEntry { line, selector: RuleSelector::All });
        return;
    };
    let before = out.len();
    let mut malformed = false;
    let mut off = 0usize;
    for part in list.split(|&b| b == b',') {
        let lead = part.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
        let code = trim_end(&part[lead..]);
        let start = (off + lead) as u32;
        off += part.len() + 1;
        if code.is_empty() {
            continue;
        }
        let len = code.len() as u32;
        match std::str::from_utf8(code).ok().and_then(crate::config::parse_selector_exact) {
            Some(selector) => {
                if !super::all().any(|d| selector.matches(d.code)) {
                    bad(BadCode { start, len, kind: BadCodeKind::Unknown });
                }
                out.push(SuppressionEntry { line, selector });
            }
            None => {
                malformed = true;
                bad(BadCode { start, len, kind: BadCodeKind::Malformed });
            }
        }
    }
    if out.len() == before && !malformed {
        // `ignore[]` (or only commas/blanks): almost certainly a mistake, and suppressing
        // everything would hide it.
        bad(BadCode { start: 0, len: 0, kind: BadCodeKind::Malformed });
    }
}

/// The entry for a `# noqa` that covers F401 on `line`: suppresses PM405 (unused import) only.
pub fn noqa_f401(line: u32) -> SuppressionEntry {
    SuppressionEntry { line, selector: RuleSelector::Prefix { value: 405, digits: 3 } }
}

fn trim_end(mut s: &[u8]) -> &[u8] {
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}

/// Entries of one file: `entries[start..start + len]`, sorted by line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileSpan {
    file: FileId,
    start: u32,
    len: u32,
}

/// Inline `# pymapper: ignore[...]` and F401 `# noqa` suppressions of every file, from the facts.
/// Malformed codes suppress nothing; they, unknown codes and empty lists (`ignore[]`) are passed
/// to `bad(file, line, code, kind)` (`code` is empty for an empty list), in file and line order.
/// The caller may append pyproject suppressions above the index file ids before build.
pub fn suppressions_builder(ix: &Index, bad: impl FnMut(u32, u32, &[u8], BadCodeKind)) -> SuppressionsBuilder {
    suppressions_for_paths(ix, &[], bad)
}

/// Generated markers are the first suppression row. Only a marked file needs
/// a permissions check. Executable scripts and explicit targets remain reviewable.
pub(crate) fn skip_generated(ix: &Index, f: u32, explicit: &[PathBuf]) -> bool {
    let run = ix.file_facts(f).suppressions;
    if run.is_empty() || ix.facts().suppressions.kind[run.start as usize] != sup_kind::GENERATED {
        return false;
    }
    let path = ix.file_path(f);
    if explicit.iter().any(|p| !ix.project_root().starts_with(p) && path.starts_with(p)) {
        return false;
    }
    !path.metadata().is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

/// Apply generated-file defaults outside explicitly requested files or subdirectories.
pub fn suppressions_for_paths(ix: &Index, explicit: &[PathBuf], mut bad: impl FnMut(u32, u32, &[u8], BadCodeKind)) -> SuppressionsBuilder {
    let mut b = SuppressionsBuilder::new();
    let st = &ix.facts().suppressions;
    let mut entries = Vec::new();
    for f in 0..ix.file_count() {
        let range = ix.file_facts(f).suppressions.range();
        if range.is_empty() {
            continue;
        }
        entries.clear();
        let view = ix.file_view(f);
        for r in range {
            let line = st.line[r];
            if st.kind[r] == sup_kind::GENERATED {
                if skip_generated(ix, f, explicit) {
                    for value in [1, 2, 4, 5] {
                        entries.push(SuppressionEntry { line: 0, selector: RuleSelector::Prefix { value, digits: 1 } });
                    }
                }
                continue;
            }
            if st.kind[r] == sup_kind::FILE_NOQA_F401 {
                entries.push(noqa_f401(0));
                continue;
            }
            if st.kind[r] == sup_kind::NOQA_F401 {
                entries.push(noqa_f401(line));
                continue;
            }
            if st.kind[r] == sup_kind::ALL {
                parse_codes(line, None, &mut entries, |_| {});
            }
            let codes = view.chain(st.codes[r]);
            if st.kind[r] == sup_kind::CODES && codes.is_empty() {
                bad(f, line, b"", BadCodeKind::Malformed);
            }
            for &s in codes {
                let code = ix.str(s);
                parse_codes(line, Some(code), &mut entries, |e| bad(f, line, code, e.kind));
            }
        }
        b.push_file(FileId(f), &entries);
    }
    b
}

/// Collects per-file suppressions into a [`Suppressions`] table.
#[derive(Clone, Debug, Default)]
pub struct SuppressionsBuilder {
    files: Vec<FileSpan>,
    entries: Vec<SuppressionEntry>,
}

impl SuppressionsBuilder {
    /// An empty builder.
    pub fn new() -> SuppressionsBuilder {
        SuppressionsBuilder::default()
    }

    /// Adds a file's entries (any order). Files without entries need not be added; adding the
    /// same file twice merges the entries.
    pub fn push_file(&mut self, file: FileId, entries: &[SuppressionEntry]) {
        if entries.is_empty() {
            return;
        }
        let start = self.entries.len();
        self.entries.extend_from_slice(entries);
        self.entries[start..].sort_unstable_by_key(|e| e.line);
        let len = u32::try_from(entries.len()).expect("more than u32::MAX suppressions in one file");
        let start = u32::try_from(start).expect("more than u32::MAX suppressions");
        self.files.push(FileSpan { file, start, len });
    }

    /// Finishes the table. O(entries) when files were pushed in increasing id order (as the
    /// loader does); otherwise they are regrouped once.
    pub fn build(self) -> Suppressions {
        let SuppressionsBuilder { mut files, entries } = self;
        if files.windows(2).all(|w| w[0].file < w[1].file) {
            return Suppressions { files, entries };
        }
        files.sort_by_key(|s| s.file); // stable: keeps push order within a file
        let mut out_files: Vec<FileSpan> = Vec::with_capacity(files.len());
        let mut out_entries = Vec::with_capacity(entries.len());
        for span in &files {
            let s = span.start as usize;
            let chunk = &entries[s..s + span.len as usize];
            let start = out_entries.len() as u32;
            out_entries.extend_from_slice(chunk);
            match out_files.last_mut() {
                Some(last) if last.file == span.file => {
                    last.len += span.len;
                    let s = last.start as usize;
                    out_entries[s..].sort_by_key(|e| e.line);
                }
                _ => out_files.push(FileSpan { file: span.file, start, len: span.len }),
            }
        }
        Suppressions { files: out_files, entries: out_entries }
    }
}

/// Every inline suppression of the run. Memory is proportional to the number of directives
/// (files without any cost nothing); lookups are two binary searches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Suppressions {
    files: Vec<FileSpan>,
    entries: Vec<SuppressionEntry>,
}

impl Suppressions {
    /// No suppressions.
    pub fn new() -> Suppressions {
        Suppressions::default()
    }

    /// Total number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// A file's entries, sorted by line.
    pub fn for_file(&self, file: FileId) -> &[SuppressionEntry] {
        match self.files.binary_search_by_key(&file, |s| s.file) {
            Ok(i) => {
                let s = self.files[i];
                &self.entries[s.start as usize..(s.start + s.len) as usize]
            }
            Err(_) => &[],
        }
    }

    /// Whether a finding of `rule` at `file:line` is suppressed.
    #[inline]
    pub fn is_suppressed(&self, file: FileId, line: u32, rule: Rule) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let entries = self.for_file(file);
        if entries.iter().take_while(|e| e.line == 0).any(|e| e.selector.matches(rule.0)) {
            return true;
        }
        let first = entries.partition_point(|e| e.line < line);
        entries[first..].iter().take_while(|e| e.line == line).any(|e| e.selector.matches(rule.0))
    }
}
