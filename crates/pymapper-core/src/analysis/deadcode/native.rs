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
    pub source: Source,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    CPython(&'static str),
    /// Index in analysis.native-files and line (0 for a binary).
    File(usize, u32),
}

/// CPython imports these hooks from native code. Match the Python wrapper,
/// its non-local extension import and the callback signature together.
pub(super) fn cpython(ix: &Index, imp: &Imports) -> impl Iterator<Item = Site> {
    let callback = |wrapper: &str, ext: &str, consumer: &'static str, qid: &str, params: &[&str]| {
        let target = ix.find(qid.as_bytes())?;
        let file = ix.file(target)?;
        let owner = ix.file_node(file);
        // Import resolution prefers definitions over other bindings. A
        // native lookup needs the attribute to identify a single function.
        let name = ix.name_sym(target);
        let ff = ix.file_facts(file);
        let view = ix.file_view(file);
        let b = &ix.facts().bindings;
        let imports = &ix.facts().imports;
        if ix.kind(target) != NodeKind::Function
            || ix.children(owner).any(|v| v != target && ix.kind(v).is_def() && ix.name_sym(v) == name)
            || ff.bindings.range().any(|i| b.scope[i] == 0 && b.target_len[i] == 1 && b.target[i] == name)
            || ff.imports.range().any(|i| imports.scope[i] == 0 && imports.load(i).is_none()
                && imports.alias[i].or(imports.name[i]).or_else(|| view.import_module(i).first().copied()) == Some(name))
        {
            return None;
        }
        let mut args = view.params(target - owner).map(|r| ix.str(ix.facts().params.name[r]));
        if !params.iter().all(|p| args.next() == Some(p.as_bytes())) {
            return None;
        }
        // SQLite acquired an optional keyword-only filter in Python 3.13.
        if let Some(extra) = args.next()
            && (ext != "_sqlite3" || extra != b"filter" || args.next().is_some())
        {
            return None;
        }
        let f = ix.file(ix.find(wrapper.as_bytes())?)?;
        let view = ix.file_view(f);
        if ix.file_origin(f) != Origin::FirstParty || !ix.file_facts(f).imports.range().any(|r| {
            let m = imp.module_node(r);
            imports.scope[r] == 0 && imports.level[r] == 0
                && imports.flags[r] & crate::extract::facts::import_flags::TYPE_CHECKING == 0
                && matches!(view.import_module(r), [module] if ix.str(*module) == ext.as_bytes())
                && (m == NONE || ix.file(m).is_none_or(|f| ix.file_origin(f) != Origin::FirstParty))
        }) {
            return None;
        }
        Some(Site { owner, target, via: None, source: Source::CPython(consumer) })
    };
    [
        callback("sqlite3.dbapi2", "_sqlite3", "sqlite3.Connection.iterdump", "sqlite3.dump:_iterdump", &["connection"]),
        callback("ctypes._layout", "_ctypes", "ctypes field layout", "ctypes._layout:get_layout", &["cls", "input_fields", "is_struct", "base"]),
        callback("pickle", "_pickle", "object.__reduce_ex__", "copyreg:_reduce_ex", &["self", "proto"]),
        callback("importlib", "_imp", "module repr", "importlib._bootstrap:_module_repr", &["module"]),
        callback("importlib", "_imp", "lazy import", "importlib._bootstrap:_find_and_load_lazy_submodule", &["name", "import_"]),
        callback("importlib", "_imp", "import initialization", "importlib._bootstrap:_install_external_importers", &[]),
        callback("_android_support", "sys", "Android startup", "_android_support:init_streams", &["android_log_write", "stdout_prio", "stderr_prio"]),
    ].into_iter().flatten()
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
        let context = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", path.display()));
        read_file(path, limit, &mut buf).map_err(context)?;
        remaining -= buf.len() as u64;
        let mut scan = Scan { ix, imp, index, sites: &mut sites, seen: &mut seen };
        match path.extension().and_then(|e| e.to_str()) {
            Some("pyx" | "pxd" | "pyi") => {
                crate::extract::parse(&buf, Python { src: &buf, scan, module: Vec::new() });
            }
            Some("h" | "hpp" | "c" | "cc" | "cpp" | "cxx") => scan.c_api(&buf).map_err(context)?,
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

struct Assignment<'a> {
    name: &'a [u8],
    declaration: bool,
    value: Option<NodeId>,
    parens: u32,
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
            self.sites.push(Site { owner, target, via, source: Source::File(self.index, line) });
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

    // Match literal API calls, including uses in return expressions. A copy
    // of the cursor inspects only the arguments needed to identify a target.
    fn c_api(&mut self, src: &[u8]) -> io::Result<()> {
        const LIMIT: usize = 16_384;
        // Without a literal import site there can be no known receivers.
        if !src.windows(8).any(|s| s == b"PyImport") {
            return Ok(());
        }
        let mut tokens = Tokens { src, line: 1, disabled: 0, taken: 0 };
        let mut handles = FxHashMap::default();
        let mut locals = Vec::new();
        let mut depth = 0u32;
        let mut parens = 0u32;
        let mut assignment: Option<Assignment<'_>> = None;
        let (mut prior, mut before, mut prev) = (&[][..], &[][..], &[][..]);
        while let Some(word) = tokens.next() {
            let mut args = tokens;
            if word == b"(" {
                parens += 1;
            } else if word == b")" {
                parens = parens.saturating_sub(1);
            }
            match word {
                b"=" if is_identifier(prev) && !matches!(before, b"." | b"->") => {
                    // Evaluate the RHS with the old binding still visible.
                    let declaration = before == b"*" || is_identifier(before);
                    let value = match args.next() {
                        Some(b"NULL" | b"nullptr" | b"0") if prior == b"PyObject" && before == b"*" => Some(NONE),
                        Some(s) => handles.get(s).copied(),
                        None => None,
                    }.filter(|_| args.ends_value(parens));
                    assignment = Some(Assignment { name: prev, declaration, value, parens });
                }
                b"{" if (before == b"auto" || (prior == b"PyObject" && before == b"*"))
                    && let Some((name, line)) = args.braced_import() => {
                    let value = self.module(name);
                    if let Some(m) = value {
                        self.record(m, None, line);
                    }
                    assignment = Some(Assignment { name: prev, declaration: true, value, parens });
                    tokens = args;
                }
                b"Py_CLEAR" if args.next() == Some(b"(") => {
                    if let Some(name) = args.next() && args.next() == Some(b")") && let Some(m) = handles.get_mut(name) {
                        *m = NONE;
                    }
                }
                b"PyImport_ImportModule" if !matches!(prev, b"." | b"->") => {
                    if let Some(m) = args.import().and_then(|name| self.module(name)) {
                        self.record(m, None, tokens.line);
                        if let Some(write) = &mut assignment
                            && (prev == b"=" || (before == b"=" && matches!(prev, b"(" | b"::")))
                            && (prev != b"(" || args.next() == Some(b")"))
                            && args.ends_value(write.parens)
                        {
                            write.value = Some(m);
                        }
                    }
                }
                b"PyObject_GetAttrString" | b"PyObject_CallMethod" | b"PyImport_ImportModuleAttrString"
                    if !matches!(prev, b"." | b"->") && args.next() == Some(b"(") => {
                    let owner = match args.receiver() {
                        Some(s) if word == b"PyImport_ImportModuleAttrString" => quoted(s).and_then(|n| self.module(n)),
                        Some(b"PyImport_ImportModule") => args.import().and_then(|n| self.module(n)),
                        Some(name) => handles.get(name).copied().filter(|&m| m != NONE),
                        None => None,
                    };
                    if let Some(m) = owner && args.next() == Some(b",") && let Some(name) = args.next().and_then(quoted)
                        && matches!(args.next(), Some(b")" | b","))
                    {
                        self.record(m, Some(name), tokens.line);
                    }
                }
                b"," if parens != 0 => {}
                b")" if assignment.as_ref().is_none_or(|a| a.parens <= parens) => {}
                b";" | b"," | b"{" | b"}" | b")" => {
                    // An uninitialised pointer still has a declaring scope.
                    if assignment.is_none() && before == b"*" && (prior == b"PyObject" || handles.contains_key(prev)) {
                        assignment = Some(Assignment { name: prev, declaration: true, value: Some(NONE), parens });
                    }
                    if let Some(Assignment { name, declaration, value, .. }) = assignment.take() {
                        let old = handles.get(name).copied();
                        // A block-local declaration shadows its outer handle.
                        // NONE preserves the declaring scope of a cleared handle.
                        if let Some(m) = value.or_else(|| old.map(|_| NONE)) {
                            let local = depth > 0 && (declaration || old.is_none());
                            if (local && locals.len() == LIMIT) || (old.is_none() && handles.len() == LIMIT) {
                                return Err(io::Error::new(io::ErrorKind::InvalidData, "more than 16384 active native bindings"));
                            }
                            if local {
                                locals.push((depth, name, old));
                            }
                            handles.insert(name, m);
                        }
                    }
                    if word == b"{" {
                        depth += 1;
                    } else if word == b"}" {
                        while locals.last().is_some_and(|entry| entry.0 == depth) {
                            let (_, name, old) = locals.pop().expect("local at this depth");
                            handles.remove(name);
                            if let Some(m) = old {
                                handles.insert(name, m);
                            }
                        }
                        depth = depth.saturating_sub(1);
                    }
                }
                _ => {}
            }
            (prior, before, prev) = (before, prev, word);
        }
        Ok(())
    }
}

/// Borrowed token slices. Skip comments, quoted contents and preprocessing
/// lines before interpreting punctuation as assignments or block boundaries.
#[derive(Clone, Copy)]
struct Tokens<'a> {
    src: &'a [u8],
    line: u32,
    disabled: u32,
    taken: u64,
}

impl<'a> Tokens<'a> {
    fn ends_value(&mut self, parens: u32) -> bool {
        match self.next() {
            Some(b")") => parens > 0,
            None | Some(b";" | b",") => true,
            _ => false,
        }
    }

    /// A simple handle, including `(m)` and `(PyObject *)m`.
    fn receiver(&mut self) -> Option<&'a [u8]> {
        let first = self.next()?;
        if first != b"(" { return Some(first); }
        let name = self.next()?;
        match self.next()? {
            b")" => Some(name),
            b"*" if name == b"PyObject" && self.next()? == b")" => self.next(),
            _ => None,
        }
    }

    fn import(&mut self) -> Option<&'a [u8]> {
        if self.next()? != b"(" { return None; }
        let name = quoted(self.next()?)?;
        (self.next()? == b")").then_some(name)
    }

    fn braced_import(&mut self) -> Option<(&'a [u8], u32)> {
        if self.next()? != b"PyImport_ImportModule" { return None; }
        let line = self.line;
        let name = self.import()?;
        (self.next()? == b"}").then_some((name, line))
    }

    // Only literal 0/1 conditions. Both branches of unknown macros remain
    // possible. The low bit tracks an already-taken arm at this nesting level.
    fn directive(&mut self, line: &[u8]) {
        let mut fields = line.split(u8::is_ascii_whitespace).filter(|v| !v.is_empty());
        let Some(kind) = fields.next() else { return };
        match kind {
            b"if" | b"ifdef" | b"ifndef" if self.disabled > 0 => self.disabled += 1,
            b"if" | b"ifdef" | b"ifndef" => self.taken <<= 1,
            b"endif" => {
                self.disabled = self.disabled.saturating_sub(1);
                if self.disabled == 0 { self.taken >>= 1; }
            }
            b"else" | b"elif" if self.disabled <= 1 => self.disabled = (self.taken & 1) as u32,
            _ => {}
        }
        if self.disabled == 0 && matches!(kind, b"if" | b"elif")
            && let Some(value) = fields.next()
            && fields.next().is_none_or(|s| s.starts_with(b"//") || s.starts_with(b"/*"))
        {
            match value {
                b"0" => self.disabled = 1,
                b"1" => self.taken |= 1,
                _ => {}
            }
        }
    }

    fn next(&mut self) -> Option<&'a [u8]> {
        loop {
            let s = self.src;
            let mut emit = false;
            let n = match s {
                [] => return None,
                [b'/', b'*', ..] => s[2..].windows(2).position(|p| p == b"*/").map_or(s.len(), |i| i + 4),
                [b'/', b'/', ..] | [b'#', ..] => {
                    let end = s.iter().enumerate().find(|&(i, &b)| b == b'\n' && !s[..i].ends_with(b"\\")
                        && !s[..i].ends_with(b"\\\r")).map_or(s.len(), |(i, _)| i);
                    if s[0] == b'#' {
                        self.directive(&s[1..end]);
                    }
                    end
                }
                [b, ..] if b.is_ascii_whitespace() => s.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(s.len()),
                [b'"' | b'\'', ..] => {
                    emit = true;
                    let mut i = 1;
                    while i < s.len() {
                        let c = s[i];
                        i += 1;
                        if c == s[0] { break; }
                        if c == b'\\' { i += 1; }
                    }
                    i.min(s.len())
                }
                [b, ..] if b.is_ascii_alphanumeric() || *b == b'_' || *b >= 0x80 => {
                    emit = true;
                    let number = b.is_ascii_digit();
                    let n = s.iter().position(|&c| !(c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 || (number && c == b'\'')))
                        .unwrap_or(s.len());
                    if s.get(n) == Some(&b'"') && matches!(&s[..n], b"R" | b"u8R" | b"uR" | b"UR" | b"LR") {
                        raw_string(s, n + 1)
                    } else {
                        n
                    }
                }
                [b'=' | b'!' | b'<' | b'>', b'=', ..] | [b'-', b'>', ..] | [b':', b':', ..] => { emit = true; 2 }
                _ => { emit = true; 1 }
            };
            let (word, rest) = s.split_at(n);
            self.src = rest;
            self.line += word.iter().filter(|&&c| c == b'\n').count() as u32;
            if emit && self.disabled == 0 {
                return Some(word);
            }
        }
    }
}

/// A C++ raw string ends at `)` followed by the same delimiter and a quote.
fn raw_string(src: &[u8], start: usize) -> usize {
    let Some(n) = src[start..].iter().take(17).position(|&b| b == b'(') else { return src.len() };
    let key = &src[start..start + n];
    let body = start + n + 1;
    let close = src[body..].windows(n + 2).position(|s| s[0] == b')' && s[1..].starts_with(key) && s[n + 1] == b'"');
    close.map_or(src.len(), |i| body + i + n + 2)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_handles_follow_rhs_and_block_scope() {
        let defs = "def run(): pass\ndef nested(): pass\ndef stale(): pass\n";
        let f = super::super::tests::fx(&[("left.py", defs), ("right.py", defs)]);
        let mut sites = Vec::new();
        let mut seen = FxHashSet::default();
        let mut scan = Scan { ix: &f.ix, imp: &f.imp, index: 0, sites: &mut sites, seen: &mut seen };
        scan.c_api(br#"
static PyObject *
dispatch(void)
{
    PyObject *m = PyImport_ImportModule("left");
    if (m == nullptr) { return nullptr; }
    {
        PyObject *m = PyImport_ImportModule("right");
        m = PyObject_GetAttrString(m, "nested");
        PyObject_GetAttrString(m, "stale");
    }
    int x = 0; /* An inactive callback
    PyObject_GetAttrString(m, "stale");
    */
    const char *example = R"doc(example "; PyObject_GetAttrString(m, "stale"); )doc";
#if 0
    PyObject_GetAttrString(m, "stale");
#endif
    return PyObject_CallMethod(
        m, "run", nullptr);
}
"#).expect("small native fixture");
        let targets: Vec<_> = sites.iter().filter(|s| s.owner != s.target)
            .map(|s| (f.ix.qid_string(s.target), s.source)).collect();
        assert_eq!(targets, [("right:nested".to_owned(), Source::File(0, 9)), ("left:run".to_owned(), Source::File(0, 19))]);
    }
}
