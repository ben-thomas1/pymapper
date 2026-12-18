//! SARIF 2.1.0: one run; `tool.driver.rules` lists the rules that have results (code order,
//! summary as `shortDescription`, explanation as `help`); results reference them by
//! `ruleIndex`.
//!
//! - `level`: error -> `error`, warning -> `warning`, info -> `note`.
//! - Locations: `artifactLocation.uri` is the percent-encoded relative path with `uriBaseId`
//!   `%SRCROOT%` (the absolute project root). The region uses one-based Unicode code points.
//!   Omit columns that cannot be verified without the source.
//! - `logicalLocations[0].fullyQualifiedName`: the symbol's stable qualified id.
//! - `partialFingerprints["pymapperKey/v1"]`: hash of the baseline key (rule + stable id +
//!   stable arguments), so code-scanning services track a finding across runs and edits.
//! - `pymapperOccurrence/v1`: stable finding hash distinguishing repeated baseline keys.
//! - `properties.confidence`: 0-100.

use std::io::Read;

use super::baseline::KeyBuf;
use super::buf::{Out, push_hex64, push_u32};
use super::json::{PROJECT_URL, key, key_u32, push_str, rule_url, write_reasons};
use super::Report;
use crate::rules::codes::{DUPLICATE_CODE, IMPORT_CYCLE};
use crate::rules::{Arg, CODE_SPACE, FileId, Finding, Location, Rule, Severity, SymbolId};

const SCHEMA: &str = "https://docs.oasis-open.org/sarif/sarif/v2.1.0/errata01/os/schemas/sarif-schema-2.1.0.json";

/// Findings arrive in file order. Only SARIF needs the source, and only one file at a time.
#[derive(Default)]
struct Columns {
    file: Option<FileId>,
    bytes: Vec<u8>,
    starts: Vec<u32>,
}

impl Columns {
    fn get(&mut self, r: &Report<'_>, loc: Location) -> Option<u32> {
        if loc.col <= 1 {
            return (loc.col == 1).then_some(1);
        }
        if self.file != Some(loc.file) {
            self.file = Some(loc.file);
            self.bytes.clear();
            self.starts.clear();
            let mut file = std::fs::File::open(r.ctx().source_path(loc.file)?).ok()?;
            if file.read_to_end(&mut self.bytes).is_err() || self.bytes.len() > crate::lex::MAX_SOURCE_LEN {
                self.bytes.clear();
                return None;
            }
            if !self.bytes.is_ascii() {
                self.starts.push(0);
                crate::extract::lines::line_starts(&self.bytes, &mut self.starts);
            }
        }
        if self.bytes.is_empty() {
            return None;
        }
        if self.starts.is_empty() {
            return Some(loc.col);
        }
        let start = *self.starts.get(loc.line as usize - 1)? as usize;
        let prefix = self.bytes.get(start..start + loc.col as usize - 1)?;
        let text = std::str::from_utf8(prefix).ok()?;
        let text = if start == 0 { text.strip_prefix('\u{feff}').unwrap_or(text) } else { text };
        Some(text.chars().count() as u32 + 1)
    }
}

fn artifact(b: &mut Vec<u8>, path: &[u8]) {
    b.extend_from_slice(b"{\"artifactLocation\":{\"uri\":\"");
    if path.starts_with(b"/") {
        b.extend_from_slice(b"file://");
        push_uri(b, path);
        b.extend_from_slice(b"\"}");
    } else {
        push_uri(b, path);
        b.extend_from_slice(b"\",\"uriBaseId\":\"%SRCROOT%\"}");
    }
}

fn related(r: &Report<'_>, f: &Finding, b: &mut Vec<u8>, tmp: &mut Vec<u8>) {
    let extra = r.findings().extra(f);
    if f.rule == DUPLICATE_CODE {
        if let Some(d) = super::Duplicate::from_finding(r.findings(), f) {
            tmp.clear();
            r.ctx().write_root_path(d.other.file, tmp);
            b.extend_from_slice(b",\"relatedLocations\":[{\"id\":1,\"message\":{\"text\":\"Other copy\"},\"physicalLocation\":");
            artifact(b, tmp);
            if tmp.ends_with(b".ipynb") {
                b.extend_from_slice(b"},\"properties\":{\"virtualStartLine\":");
                push_u32(b, d.other.line);
                key_u32(b, "virtualEndLine", d.other_end);
                if let Some((cell, local)) = r.cell_at(d.other) {
                    key_u32(b, "cell", cell);
                    key_u32(b, "cellLine", local);
                }
                b.extend_from_slice(b"}}]");
            } else {
                b.extend_from_slice(b",\"region\":{\"startLine\":");
                push_u32(b, d.other.line);
                key_u32(b, "endLine", d.other_end.max(d.other.line));
                b.extend_from_slice(b"}}}]");
            }
        }
    } else if f.rule == IMPORT_CYCLE {
        let mut count = 0;
        for &member in extra {
            let Arg::Symbol(symbol) = member else { continue };
            let Some(file) = r.ctx().symbol_file(symbol) else { continue };
            if file == f.loc.file {
                continue;
            }
            if count == 0 {
                b.extend_from_slice(b",\"relatedLocations\":[");
            } else {
                b.push(b',');
            }
            count += 1;
            b.extend_from_slice(b"{\"id\":");
            push_u32(b, count);
            b.extend_from_slice(b",\"message\":{\"text\":");
            tmp.clear();
            r.ctx().write_symbol_id(symbol, tmp);
            push_str(b, tmp);
            b.extend_from_slice(b"},\"physicalLocation\":");
            tmp.clear();
            r.ctx().write_root_path(file, tmp);
            artifact(b, tmp);
            b.extend_from_slice(b"}}");
        }
        if count > 0 {
            b.push(b']');
        }
    }
}

fn level(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "note",
    }
}

pub(super) fn write(r: &Report<'_>, summary: &super::Summary<'_>, out: &mut Out<'_>) {
    // Rules with results, in code order, and code -> ruleIndex.
    let mut index = [u16::MAX; CODE_SPACE];
    for f in r.iter() {
        index[f.rule.code() as usize] = 0;
    }
    let mut rules: Vec<Rule> = Vec::new();
    for (code, slot) in index.iter_mut().enumerate() {
        if *slot == 0 {
            *slot = rules.len() as u16;
            rules.push(Rule(code as u16));
        }
    }

    let b = out.buf();
    b.extend_from_slice(b"{\n  \"$schema\": ");
    push_str(b, SCHEMA.as_bytes());
    b.extend_from_slice(b",\n  \"version\": \"2.1.0\",\n  \"runs\": [\n    {\n      \"tool\": {\n        \"driver\": {");
    key(b, "name", true);
    push_str(b, b"pymapper");
    key(b, "version", false);
    push_str(b, env!("CARGO_PKG_VERSION").as_bytes());
    key(b, "informationUri", false);
    push_str(b, PROJECT_URL.as_bytes());
    key(b, "rules", false);
    b.push(b'[');
    for (i, rule) in rules.iter().enumerate() {
        let def = rule.def();
        let b = out.buf();
        b.extend_from_slice(if i == 0 { b"\n          {" } else { b",\n          {" });
        key(b, "id", true);
        push_code(b, *rule);
        key(b, "name", false);
        push_str(b, def.name.as_bytes());
        key(b, "helpUri", false);
        rule_url(b, *rule);
        key(b, "shortDescription", false);
        b.extend_from_slice(b"{\"text\":");
        push_str(b, def.summary.as_bytes());
        b.extend_from_slice(b"},\"help\":{\"text\":");
        push_str(b, def.explanation.as_bytes());
        b.extend_from_slice(b",\"markdown\":");
        push_str(b, def.explanation.as_bytes());
        b.extend_from_slice(b"},\"defaultConfiguration\":{\"level\":");
        push_str(b, level(def.severity).as_bytes());
        b.extend_from_slice(b"},\"properties\":{\"category\":");
        push_str(b, def.rule().category().map_or("", |c| c.title()).as_bytes());
        key(b, "cost", false);
        push_str(b, def.cost.as_str().as_bytes());
        b.extend_from_slice(b"}}");
        out.maybe_flush();
    }
    let b = out.buf();
    b.extend_from_slice(if rules.is_empty() { b"]" } else { b"\n        ]" });
    b.extend_from_slice(b"}\n      },");
    let incomplete = summary.notes.incomplete.any();
    let duplicates = index[DUPLICATE_CODE.code() as usize] != u16::MAX;
    if incomplete || duplicates {
        b.extend_from_slice(b"\n      \"properties\":{");
        if incomplete {
            b.extend_from_slice(b"\"partial\":true");
            super::json::write_incomplete(b, summary.notes.incomplete);
        }
        if duplicates {
            let (pairs, copies) = r.duplicate_counts();
            key(b, "duplicatePairs", !incomplete);
            push_u32(b, pairs);
            key_u32(b, "duplicateFindings", copies);
        }
        b.extend_from_slice(b"},");
    }
    let mut root = Vec::new();
    r.ctx().write_root_dir(&mut root);
    if root.starts_with(b"/") {
        b.extend_from_slice(b"\n      \"originalUriBaseIds\":{\"%SRCROOT%\":{\"uri\":\"file://");
        push_uri(b, &root);
        if !root.ends_with(b"/") {
            b.push(b'/');
        }
        b.extend_from_slice(b"\"}},");
    }
    b.extend_from_slice(b"\n      \"columnKind\": \"unicodeCodePoints\",\n      \"results\": [");
    let mut columns = Columns::default();

    let mut msg = String::with_capacity(super::SCRATCH);
    let mut sym = Vec::with_capacity(super::SCRATCH);
    let ids = r.ids();
    let mut keybuf = KeyBuf::new();
    for (i, f) in r.iter().enumerate() {
        r.message(f, &mut msg);
        r.symbol_id(f, &mut sym);
        let hash = keybuf.hash(r, f);
        let end = r.end_line(f);
        let def = f.rule.def();
        let b = out.buf();
        b.extend_from_slice(if i == 0 { b"\n        {" } else { b",\n        {" });
        key(b, "ruleId", true);
        push_code(b, f.rule);
        key_u32(b, "ruleIndex", u32::from(index[f.rule.code() as usize]));
        key(b, "level", false);
        push_str(b, level(def.severity).as_bytes());
        key(b, "message", false);
        b.extend_from_slice(b"{\"text\":");
        push_str(b, msg.as_bytes());
        b.push(b'}');
        if f.loc.file != FileId::NONE {
            key(b, "locations", false);
            b.extend_from_slice(b"[{\"physicalLocation\":");
            artifact(b, r.path(f));
            if f.loc.line > 0 && !r.path(f).ends_with(b".ipynb") {
                b.extend_from_slice(b",\"region\":{\"startLine\":");
                push_u32(b, f.loc.line);
                if let Some(column) = columns.get(r, f.loc) {
                    key_u32(b, "startColumn", column);
                }
                if end > f.loc.line {
                    key_u32(b, "endLine", end);
                }
                b.push(b'}');
            }
            b.extend_from_slice(b"}");
            if f.symbol != SymbolId::NONE {
                b.extend_from_slice(b",\"logicalLocations\":[{\"fullyQualifiedName\":");
                push_str(b, &sym);
                b.extend_from_slice(b"}]");
            }
            b.extend_from_slice(b"}]");
        } else if f.symbol != SymbolId::NONE {
            key(b, "locations", false);
            b.extend_from_slice(b"[{\"logicalLocations\":[{\"fullyQualifiedName\":");
            push_str(b, &sym);
            b.extend_from_slice(b"}]}]");
        }
        related(r, f, b, &mut sym);
        key(b, "partialFingerprints", false);
        b.extend_from_slice(b"{\"pymapperKey/v1\":\"");
        push_hex64(b, hash);
        b.extend_from_slice(b"\",\"pymapperOccurrence/v1\":\"");
        push_hex64(b, ids.get(i).hash);
        b.extend_from_slice(b"\"}");
        key(b, "properties", false);
        b.extend_from_slice(b"{\"confidence\":");
        push_u32(b, u32::from(f.confidence));
        if let Some(d) = super::Duplicate::from_finding(r.findings(), f) {
            key_u32(b, "codeLines", d.code_lines);
            key_u32(b, "otherCodeLines", d.other_lines);
            if r.path(f).ends_with(b".ipynb") {
                key_u32(b, "virtualStartLine", f.loc.line);
                key_u32(b, "virtualEndLine", end);
            }
        }
        if let Some((cell, local)) = r.cell(f) {
            key_u32(b, "cell", cell);
            key_u32(b, "cellLine", local);
        }
        write_reasons(b, f);
        b.extend_from_slice(b"}}");
        out.maybe_flush();
    }
    let b = out.buf();
    b.extend_from_slice(if r.is_empty() { b"]" } else { b"\n      ]" });
    b.extend_from_slice(b"\n    }\n  ]\n}\n");
    out.maybe_flush();
}

/// `"PMxxx"`.
fn push_code(b: &mut Vec<u8>, rule: Rule) {
    b.push(b'"');
    super::buf::push_code(b, rule.code());
    b.push(b'"');
}

/// Percent-encodes a relative path as a URI reference (RFC 3986): unreserved characters and
/// `/` stay, every other byte (including non-ASCII and invalid UTF-8) becomes `%XX`. The
/// result is plain ASCII without `"` or `\`, so it needs no JSON escaping.
pub(crate) fn push_uri(b: &mut Vec<u8>, path: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &c in path {
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~' | b'/') {
            b.push(c);
        } else {
            b.extend_from_slice(&[b'%', HEX[(c >> 4) as usize], HEX[(c & 0xf) as usize]]);
        }
    }
}
