//! A versioned, path-independent comparison of front-end output. Use a fresh
//! interner per file. Never hash Rust's Debug, Hash, native layout or usize.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, ensure};
use pymapper_core::extract::facts::{FactStore, extract_with, render};
use pymapper_core::extract::{MetricsScratch, MetricsTable, MetricsVisitor};
use pymapper_core::intern::{Interner, Sym};
use pymapper_core::lex::Lexer;
use pymapper_core::walk::{WalkOptions, walk};
use rayon::prelude::*;

#[derive(clap::Args)]
pub struct Args {
    /// Directories (or files) to digest. Each gets its own line.
    #[arg(required = true)]
    pub dirs: Vec<PathBuf>,
    /// Also print one digest per file to locate changes.
    #[arg(long)]
    pub files: bool,
    /// Fail if the digests differ. Supply one v2-HEX value per input in order.
    #[arg(long)]
    pub expect: Vec<String>,
}

// FNV-1a 64. Lengths and integers use little-endian encoding, including
// symbol ids (0 means absent). Bump the version when changing the encoding.
const VERSION: &str = "v2";

struct Digest(u64);

impl Digest {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.feed(&(bytes.len() as u64).to_le_bytes());
        self.feed(bytes);
    }

    fn word(&mut self, value: impl Into<u32>) {
        self.feed(&value.into().to_le_bytes());
    }
}

pub fn run(args: &Args) -> anyhow::Result<ExitCode> {
    ensure!(args.expect.is_empty() || args.expect.len() == args.dirs.len(), "supply one --expect per input");
    ensure!(args.expect.iter().all(|s| s.split_once('-').is_some_and(|(v, _)| v == VERSION)), "expected a {VERSION}-HEX digest");
    let mut ok = true;
    for (i, dir) in args.dirs.iter().enumerate() {
        let w = walk(&[dir], &WalkOptions::everything());
        if let Some(d) = w.diagnostics.first() {
            anyhow::bail!("{d}");
        }
        let mut paths: Vec<&Path> = w.files.iter().collect();
        ensure!(!paths.is_empty(), "no Python files in {}", dir.display());
        paths.sort_unstable();
        let digests: Vec<_> = paths.par_iter().map(|p| {
            let src = std::fs::read(p).with_context(|| format!("cannot read {}", p.display()))?;
            Ok::<_, anyhow::Error>((src.len(), source_digest(&src)))
        }).collect();
        let mut all = Digest::new();
        let mut bytes = 0u64;
        for (p, d) in paths.iter().zip(digests) {
            let (len, hash) = d?;
            bytes += len as u64;
            if args.files {
                println!("{VERSION}-{hash:016x} {}", p.display());
            }
            // Include relative names to catch renames across worktrees.
            let rel = p.strip_prefix(dir).unwrap_or(p);
            all.bytes(rel.as_os_str().as_encoded_bytes());
            all.feed(&hash.to_le_bytes());
        }
        let got = format!("{VERSION}-{:016x}", all.0);
        println!("{got} {} files {bytes} bytes {}", paths.len(), dir.display());
        if let Some(expected) = args.expect.get(i) && *expected != got {
            eprintln!("{}: expected {expected}, got {got}", dir.display());
            ok = false;
        }
    }
    Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn source_digest(src: &[u8]) -> u64 {
    let mut h = Digest::new();
    let mut st = FactStore::default();
    let mut strs = Interner::new();
    let mut scratch = MetricsScratch::default();
    let mut metrics = MetricsTable::new();
    let m = MetricsVisitor::new(src, &mut scratch, &mut metrics);
    let (mut ff, mut m) = extract_with(src, &mut st, &mut strs, m);
    ff.doc_lines = m.file_doc_lines();

    macro_rules! words {
        ($($v:expr),+ $(,)?) => { $(h.word($v);)+ };
    }
    let sym = |v: Option<Sym>| v.map_or(0, Sym::to_raw);
    words!(ff.lines, ff.flags, ff.doc_lines, ff.main_line);
    for r in [ff.defs, ff.decorators, ff.bases, ff.params, ff.imports, ff.calls, ff.bindings,
              ff.branches, ff.decls, ff.names, ff.exports, ff.evidence, ff.diags, ff.suppressions] {
        words!(r.start, r.len);
    }
    let d = &st.defs;
    for i in ff.defs.range() {
        words!(d.kind[i], d.flags[i], sym(d.name[i]), d.parent[i], d.start[i], d.end[i],
               d.start_line[i], d.end_line[i], d.name_line[i], d.name_col[i],
               d.decorators_len[i], d.bases_len[i], d.params[i], d.params_len[i]);
    }
    let d = &st.decorators;
    for i in ff.decorators.range() {
        words!(d.owner[i], d.chain[i].to_raw(), d.chain_len[i], d.flags[i]);
    }
    let b = &st.bases;
    for i in ff.bases.range() {
        words!(b.owner[i], b.chain[i].to_raw(), b.chain_len[i], sym(b.keyword[i]), b.flags[i]);
    }
    for i in ff.params.range() {
        words!(st.params.name[i].to_raw(), st.params.flags[i]);
    }
    let a = &st.imports;
    for i in ff.imports.range() {
        words!(a.scope[i], a.module[i].to_raw(), a.module_len[i], sym(a.name[i]), sym(a.alias[i]),
               a.level[i], a.flags[i], a.line[i], a.col[i], a.module_dline[i], a.module_col[i]);
    }
    let c = &st.calls;
    for i in ff.calls.range() {
        words!(c.scope[i], c.chain[i].to_raw(), c.chain_len[i], c.flags[i], c.line[i], c.col[i]);
    }
    let b = &st.bindings;
    for i in ff.bindings.range() {
        words!(b.scope[i], b.target[i].to_raw(), b.target_len[i], b.kind[i], b.flags[i],
               b.value_chain[i].to_raw(), b.value_len[i], b.line[i]);
    }
    for i in ff.branches.range() {
        words!(st.branches.binding[i], st.branches.arm_end[i], st.branches.resume[i]);
    }
    for i in ff.decls.range() {
        words!(st.decls.scope[i], st.decls.kind[i], st.decls.name[i].to_raw());
    }
    for name in st.names.iter().chain(&st.exports) {
        h.word(name.to_raw());
    }
    for &v in &st.evidence {
        h.word(v);
    }
    for i in ff.diags.range() {
        words!(st.diags.kind[i], st.diags.line[i], st.diags.col[i]);
    }
    let s = &st.suppressions;
    for i in ff.suppressions.range() {
        words!(s.line[i], s.codes[i].start, s.codes[i].len, s.kind[i]);
    }
    h.bytes(render(st.file(&ff), |s| strs.resolve(s)).as_bytes());
    h.word(strs.len() as u32);
    for (sym, s) in strs.iter() {
        h.word(sym.to_raw());
        h.bytes(s);
    }
    h.word(metrics.len() as u32);
    for i in 0..metrics.len() {
        let m = metrics.row(i);
        words!(m.cyclomatic, m.cognitive, m.max_nesting, m.loc, m.distinct_operators, m.distinct_operands,
               m.operators, m.operands, m.params, m.doc_lines, m.mi.to_bits(), m.volume.to_bits());
    }
    for trivia in [false, true] {
        let lx = if trivia { Lexer::with_trivia(src) } else { Lexer::new(src) };
        let (toks, sups) = lx.tokenize();
        h.word(toks.len() as u32);
        for t in &toks {
            words!(t.kind as u8, t.start, t.len);
        }
        h.word(sups.len() as u32);
        for s in &sups {
            words!(s.start, s.codes_start, s.codes_len, s.all, s.noqa);
        }
    }
    h.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_is_deterministic_and_sees_every_layer() {
        let src = b"import os\n\ndef f(x):  # pymapper: ignore[PM401]\n    \"\"\"Doc.\"\"\"\n    return os.path.join(x, 'a.b')\n";
        let d = source_digest(src);
        assert_eq!(d, 0x182f_3822_ada7_e802, "v2 digest changed");
        assert_eq!(d, source_digest(src));
        // A fact change (call name), a position-only change, a metrics-only change (operand
        // count) and a trivia-only change (comment text) all change the digest.
        let variants: [&[u8]; 4] = [
            b"import os\n\ndef f(x):  # pymapper: ignore[PM401]\n    \"\"\"Doc.\"\"\"\n    return os.path.split(x, 'a.b')\n",
            b"import os\n\n\ndef f(x):  # pymapper: ignore[PM401]\n    \"\"\"Doc.\"\"\"\n    return os.path.join(x, 'a.b')\n",
            b"import os\n\ndef f(x):  # pymapper: ignore[PM401]\n    \"\"\"Doc.\"\"\"\n    return os.path.join(x, x)\n",
            b"import os\n\ndef f(x):  # pymapper: ignore[PM402]\n    \"\"\"Doc.\"\"\"\n    return os.path.join(x, 'a.b')\n",
        ];
        for v in variants {
            assert_ne!(source_digest(v), d, "{}", String::from_utf8_lossy(v));
        }
    }
}
