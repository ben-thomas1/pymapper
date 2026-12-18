//! Narrow evidence of calls across the Python/native boundary. Scanning
//! external files is opt-in. Neither native nor Python code is executed.

use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::extract::events::{Import, Visitor};
use crate::index::{Index, NodeId, NodeKind, NONE};
use crate::intern::{FxHashMap, FxHashSet};
use crate::resolve::{Global, Imports};
use crate::roots::{Origin, is_identifier};

#[derive(Clone, Copy, Debug)]
pub struct Site {
    pub owner: NodeId,
    pub target: NodeId,
    pub(super) via: Option<u32>,
    /// Index in analysis.native-files and line (0 for a binary).
    /// None denotes a built-in CPython callback.
    pub source: Option<(usize, u32)>,
}

/// sqlite3.Connection.iterdump imports sqlite3.dump and calls _iterdump
/// from _sqlite3. Require the actual wrapper's import. Helpers receive
/// evidence only through the ordinary call graph.
pub(super) fn sqlite(ix: &Index, imp: &Imports) -> Option<Site> {
    let db = ix.file(ix.find(b"sqlite3.dbapi2")?)?;
    let view = ix.file_view(db);
    if ix.file_origin(db) != Origin::FirstParty || !ix.file_facts(db).imports.range().any(|r| {
        let m = imp.module_node(r);
        ix.facts().imports.scope[r] == 0 && ix.facts().imports.level[r] == 0
            && ix.facts().imports.flags[r] & crate::extract::facts::import_flags::TYPE_CHECKING == 0
            && matches!(view.import_module(r), [module] if ix.str(*module) == b"_sqlite3")
            && (m == NONE || ix.file(m).is_none_or(|f| ix.file_origin(f) != Origin::FirstParty))
    }) {
        return None;
    }
    let owner = ix.find(b"sqlite3.dump")?;
    let target = ix.find(b"sqlite3.dump:_iterdump")?;
    let file = ix.file(owner)?;
    if ix.file(target) != Some(file) || ix.kind(target) != NodeKind::Function {
        return None;
    }
    let first = ix.file_view(file).params(target.checked_sub(owner)?).next()?;
    (ix.str(ix.facts().params.name[first]) == b"connection").then_some(Site { owner, target, via: None, source: None })
}

const MAX_FILE: u64 = 16 << 20;
const MAX_TOTAL: u64 = 64 << 20;

pub fn read(ix: &Index, imp: &Imports, paths: &[PathBuf]) -> io::Result<Vec<Site>> {
    if paths.len() > 64 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "at most 64 native evidence files"));
    }
    let mut sites = Vec::new();
    let mut seen = FxHashSet::default();
    let mut buf = Vec::new();
    let mut remaining = MAX_TOTAL;
    for (index, path) in paths.iter().enumerate() {
        let limit = MAX_FILE.min(remaining);
        buf.clear();
        read_file(path, limit, &mut buf).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        remaining -= buf.len() as u64;
        let mut scan = Scan { ix, imp, index, sites: &mut sites, seen: &mut seen };
        match path.extension().and_then(|e| e.to_str()) {
            Some("pyx" | "pxd" | "pyi") => {
                crate::extract::parse(&buf, Python { src: &buf, scan, module: Vec::new() });
            }
            Some("h" | "hpp" | "c" | "cc" | "cpp" | "cxx") => scan.c_api(&buf),
            Some("so" | "pyd" | "dylib" | "dll") => scan.binary(&buf),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("unsupported native evidence file {}", path.display()))),
        }
    }
    Ok(sites)
}

fn read_file(path: &Path, limit: u64, buf: &mut Vec<u8>) -> io::Result<()> {
    let file = File::options().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected a regular file"));
    }
    if meta.len() > limit || file.take(limit + 1).read_to_end(buf)? as u64 > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "native evidence exceeds 16 MiB per file or 64 MiB total"));
    }
    Ok(())
}

struct Scan<'a> {
    ix: &'a Index,
    imp: &'a Imports,
    index: usize,
    sites: &'a mut Vec<Site>,
    seen: &'a mut FxHashSet<(NodeId, NodeId, Option<u32>)>,
}

impl Scan<'_> {
    fn module(&self, text: &[u8]) -> Option<NodeId> {
        if text.is_empty() || text.len() > 256 || !text.split(|&c| c == b'.').all(is_identifier) {
            return None;
        }
        let m = self.imp.modules().node(self.imp.modules().lookup(self.ix, text)?)?;
        self.ix.file(m).filter(|&f| self.ix.file_origin(f) == Origin::FirstParty)?;
        Some(m)
    }

    fn record(&mut self, owner: NodeId, name: Option<&[u8]>, line: u32) {
        let mut via = None;
        let target = if let Some(name) = name {
            let Some(id) = self.ix.strings().get(name) else { return };
            let Some(f) = self.ix.file(owner) else { return };
            let Some(Global::Def(v) | Global::Module(v)) = self.imp.global(self.ix, f, id) else { return };
            via = self.imp.global_import(f, id);
            v
        } else {
            owner
        };
        if self.seen.insert((owner, target, via)) {
            self.sites.push(Site { owner, target, via, source: Some((self.index, line)) });
        }
    }

    // Only adjacent NUL-terminated strings that resolve as a pair. A
    // free-floating symbol name or module string cannot mark an entire package.
    fn binary(&mut self, src: &[u8]) {
        let mut previous = None;
        for text in src.split_inclusive(|&b| b == 0) {
            let Some(text) = text.strip_suffix(b"\0") else { break };
            if let Some(owner) = previous && is_identifier(text) {
                self.record(owner, Some(text), 0);
            }
            previous = self.module(text);
        }
    }

    // Common one-line C API forms. Never associate an arbitrary string
    // with the last imported module. The receiver variable must match.
    fn c_api(&mut self, src: &[u8]) {
        let mut handles = FxHashMap::default();
        let mut comment = false;
        for (line, raw) in src.split(|&b| b == b'\n').enumerate() {
            let text = raw.trim_ascii();
            if comment || text.starts_with(b"/*") {
                comment = !text.windows(2).any(|s| s == b"*/");
                continue;
            }
            if text.starts_with(b"//") || text.starts_with(b"#") { continue; }
            for stmt in text.split(|&b| b == b';') {
                if stmt.trim_ascii_start().starts_with(b"//") { break; }
                if stmt.contains(&b'}') { handles.clear(); }
                let (var, call) = match stmt.iter().position(|&c| c == b'=') {
                    Some(eq) => {
                        let var = stmt[..eq].trim_ascii().rsplit(|&b| !(b.is_ascii_alphanumeric() || b == b'_')).next().unwrap_or_default();
                        handles.remove(var);
                        (var, stmt[eq+1..].trim_ascii())
                    }
                    None => (&[][..], stmt.trim_ascii()),
                };
                let Some(open) = call.iter().position(|&b| b == b'(') else { continue };
                let mut args = call[open+1..].split(|&b| b == b',' || b == b')').map(<[u8]>::trim_ascii);
                let first = args.next().unwrap_or_default();
                let line = line as u32 + 1;
                match call[..open].trim_ascii() {
                    b"PyImport_ImportModule" => {
                        if let Some(m) = quoted(first).and_then(|n| self.module(n)) {
                            self.record(m, None, line);
                            if handles.len() < 1024 && is_identifier(var) {
                                handles.insert(var, m);
                            }
                        }
                    }
                    b"PyObject_GetAttrString" | b"PyObject_CallMethod" => {
                        if let Some(&m) = handles.get(first) && let Some(name) = args.next().and_then(quoted) {
                            self.record(m, Some(name), line);
                        }
                    }
                    b"PyImport_ImportModuleAttrString" => {
                        if let Some(m) = quoted(first).and_then(|n| self.module(n)) && let Some(name) = args.next().and_then(quoted) {
                            self.record(m, Some(name), line);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn quoted(arg: &[u8]) -> Option<&[u8]> {
    arg.strip_prefix(b"\"")?.strip_suffix(b"\"")
}

struct Python<'a> {
    src: &'a [u8],
    scan: Scan<'a>,
    module: Vec<u8>,
}

impl Visitor for Python<'_> {
    fn import(&mut self, i: &Import<'_>) {
        if i.level != 0 { return; }
        self.module.clear();
        for name in i.module {
            if !self.module.is_empty() { self.module.push(b'.'); }
            self.module.extend_from_slice(name.text(self.src));
        }
        if let Some(m) = self.scan.module(&self.module) {
            self.scan.record(m, i.name.map(|n| n.text(self.src)), i.pos.line);
        }
    }
}
