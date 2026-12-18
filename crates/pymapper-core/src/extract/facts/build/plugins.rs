//! A plugin scan needs both a recognised enumeration and a module loader
//! consuming its loop variable. Inspect only bounded expressions in the source
//! already loaded for this file.

use super::*;
use crate::lex::{Lexer, TokenKind as K};

#[derive(Clone, Copy, Debug)]
pub(super) struct Api {
    pub(super) scope: Scope,
    binding: Token,
    module: Option<Token>,
    name: Option<Token>,
}

#[derive(PartialEq, Eq)]
enum Op { Load, List, Glob, Path, Iter, Walk }

/// A scan result keyed by its original assignment. Only a loader consuming
/// this value can promote it to a persistent declaration.
#[derive(Clone, Copy, Debug)]
pub(super) struct Saved {
    at: u32,
    kind: u8,
    name: Token,
    stems: bool,
}

fn expression(src: &[u8], at: u32) -> &[u8] {
    let from = at as usize;
    src[from..src.len().min(from + 512)].trim_ascii_start()
}

fn tokens(src: &[u8], at: u32) -> impl FnMut() -> Token + '_ {
    let text = expression(src, at);
    let offset = (text.as_ptr() as usize - src.as_ptr() as usize) as u32;
    let mut lx = Lexer::new(text);
    move || {
        let mut t = lx.next_token();
        t.start += offset;
        t
    }
}

fn take(src: &[u8], next: &mut impl FnMut() -> Token, expected: &[&[u8]]) -> bool {
    expected.iter().all(|&word| next().text(src) == word)
}

fn end_of_value(t: Token) -> bool {
    matches!(t.kind, K::Newline | K::Semi | K::EndOfFile)
}

fn relative_import(arg: &[u8], lx: &mut Lexer<'_>) -> bool {
    if !take(arg, &mut || lx.next_token(), &[
        b",", b"globals", b"(", b")", b",", b"locals", b"(", b")", b",", b"[", b"]", b",", b"1",
    ]) {
        return false;
    }
    let end = lx.next_token().kind;
    end == K::RPar || (end == K::Comma && lx.next_token().kind == K::RPar)
}

pub(super) fn builtin(name: &[u8]) -> bool {
    matches!(name, b"__import__" | b"__file__" | b"globals" | b"locals")
}

impl<S: StrSink, const FULL: bool> Builder<'_, S, FULL> {
    pub(super) fn scan_binding(&mut self, binding: Token, module: Option<Token>, name: Option<Token>) {
        let scope = self.scope();
        let src = self.src;
        let text = binding.text(src);
        let mut shadow = builtin(text);
        self.sc.scan_apis.retain(|a| {
            if a.binding.text(src) != text { return true; }
            shadow |= a.scope == 0 && scope != 0;
            a.scope != scope
        });
        if (module.is_some() || shadow) && self.sc.scan_apis.len() < 32 {
            self.sc.scan_apis.push(Api { scope, binding, module, name });
        }
    }

    pub(super) fn scan_import(&mut self, i: &Import<'_>, binding: Token) {
        let src = self.src;
        let module = match i.module {
            _ if i.level != 0 || self.cur & B_TC != 0 => None,
            [m] if matches!(m.text(src), b"importlib" | b"os" | b"glob" | b"pathlib" | b"pkgutil") => Some(*m),
            [os, path] if os.text(src) == b"os" && path.text(src) == b"path" => {
                Some(if i.alias.is_none() && i.name.is_none() { *os } else { *path })
            }
            _ => None,
        };
        self.scan_binding(binding, module, i.name);
    }

    fn scan_api(&self, text: &[u8]) -> Option<&Api> {
        self.sc.scan_apis.iter().rev().find(|a| {
            a.binding.text(self.src) == text && (a.scope == 0 || a.scope == self.scope())
        })
    }

    fn scan_visible(&self, text: &[u8]) -> bool {
        let hash = identifier_hash(text);
        self.binding(hash) == Binding::Visible && !self.sc.conditional.iter().rev().take(CAPTURE_HINTS)
            .any(|&(_, scope, h, _)| scope == self.scope() && h == hash)
    }

    fn scan_op(&self, head: Token, attr: Option<Token>) -> Option<Op> {
        let text = head.text(self.src);
        let api = self.scan_api(text);
        if text == b"__import__" && attr.is_none() {
            return (api.is_none() && self.scan_visible(text) && !self.lambda_local(head)).then_some(Op::Load);
        }
        let api = api?;
        if !self.scan_visible(text) || self.lambda_local(head) { return None; }
        let name = match (api.name, attr) {
            (None, Some(n)) | (Some(n), None) => n,
            _ => return None,
        };
        match (api.module?.text(self.src), name.text(self.src)) {
            (b"importlib", b"import_module") => Some(Op::Load),
            (b"os", b"listdir" | b"scandir") => Some(Op::List),
            (b"glob", b"glob" | b"iglob") => Some(Op::Glob),
            (b"pathlib", b"Path") => Some(Op::Path),
            (b"pkgutil", b"iter_modules") => Some(Op::Iter),
            (b"pkgutil", b"walk_packages") => Some(Op::Walk),
            _ => None,
        }
    }

    fn path_call(&self, head: Token, name: &[u8], next: &mut impl FnMut() -> Token) -> bool {
        let src = self.src;
        let Some(api) = self.scan_api(head.text(src)) else { return false };
        let Some(module) = api.module else { return false };
        if !self.scan_visible(head.text(src)) { return false; }
        match (module.text(src), api.name.map(|n| n.text(src))) {
            (b"path", Some(n)) => n == name && next().kind == K::LPar,
            (b"path", None) | (b"os", Some(b"path")) => take(src, next, &[b".", name, b"("]),
            (b"os", None) => take(src, next, &[b".", b"path", b".", name, b"("]),
            _ => false,
        }
    }

    /// Resolve scanner names before the list or its imports can be rebound.
    pub(super) fn saved_scan(&self, at: u32) -> Option<Saved> {
        let expr = expression(self.src, at);
        if expr.first() == Some(&b'[') && !self.sc.scan_inputs.is_empty() {
            let source = self.projected_scan(at)?;
            let input = self.sc.scan_inputs.iter().find(|s| s.at == source && !s.stems)?;
            return Some(Saved { at, stems: true, ..*input });
        }
        let n = expr.iter().take_while(|&&b| is_ident_byte(b)).count();
        if n == 0 { return None; }
        self.scan_api(&expr[..n])?;
        let mut next = tokens(self.src, at);
        let (kind, name) = self.enumeration(next(), next(), next, true)?;
        Some(Saved { at, kind, name, stems: false })
    }

    /// Recognise a basename stripped of its .py extension, optionally excluding
    /// the package initializer. Capture the previous value for names = [... in names].
    fn projected_scan(&self, at: u32) -> Option<u32> {
        let src = self.src;
        let mut next = tokens(src, at);
        next(); // [
        let base = next();
        if !self.path_call(base, b"basename", &mut next) { return None; }
        let var = next();
        if var.kind != K::Name || var.text(src) == base.text(src)
            || !take(src, &mut next, &[b")", b"[", b":", b"-", b"3", b"]", b"for", var.text(src), b"in"]) {
            return None;
        }
        let input = next();
        let mut end = next();
        if end.kind == K::If {
            let mut test = next();
            if self.path_call(test, b"isfile", &mut next) {
                if !take(src, &mut next, &[var.text(src), b")"]) { return None; }
                end = next();
                if end.kind == K::And { test = next(); }
            }
            if test.kind == K::Not && take(src, &mut next, &[var.text(src), b".", b"endswith", b"("]) {
                let suffix = next();
                if !matches!(suffix.text(src), b"'__init__.py'" | b"\"__init__.py\"") || next().kind != K::RPar { return None; }
                end = next();
            }
        }
        if input.kind != K::Name || end.kind != K::RSqb || !end_of_value(next()) {
            return None;
        }
        Some(self.assigned(identifier_hash(input.text(src)), CAPTURE_HINTS)?.at)
    }

    pub(super) fn plugin_load(&mut self, c: &Call<'_>) {
        if self.cur & B_TC != 0 || !matches!(c.receiver, Receiver::None | Receiver::Dotted) {
            return;
        }
        let [head, ..] = c.names else { return };
        if c.names.len() > 2 || self.scan_op(*head, c.names.get(1).copied()) != Some(Op::Load) {
            return;
        }
        let scope = self.scope();
        let src = self.src;
        let arg = expression(src, c.lpar.start);
        let mut lx = Lexer::new(arg);
        lx.next_token(); // Keep the opening parenthesis for multiline argument lists.
        let mut prefix = None;
        let mut level = 0;
        for i in 0..48 {
            let t = lx.next_token();
            match t.kind {
                K::RPar | K::Comma if level == 0 => break,
                K::Newline | K::EndOfFile | K::Semi => break,
                K::LPar | K::LSqb | K::LBrace => level += 1,
                K::RPar | K::RSqb | K::RBrace => level -= 1,
                K::String if i == 0 => {
                    if let Some((s, len)) = string_content(arg, t) {
                        prefix = Some(&arg[s as usize..(s + len) as usize]);
                    }
                }
                K::FStringMiddle if i == 1 => prefix = Some(t.text(arg)),
                K::Name => {
                    let hash = identifier_hash(t.text(arg));
                    let Some(&(_, _, _, at)) = self.sc.for_names.iter().rev().find(|&&(depth, s, n, _)| {
                        depth < self.sc.blocks.len() && s == scope && hash == n
                    }) else { continue };
                    if self.assigned(hash, CAPTURE_HINTS).is_some_and(|rhs| rhs.at > at) { break; }
                    let relative = i == 0 && head.text(src) == b"__import__" && relative_import(arg, &mut lx);
                    if let Some((kind, name)) = self.scan_target(at, prefix, relative) {
                        let sym = self.strs.sym(src, name.start, name.len);
                        self.st.decls.push(scope, kind, sym);
                        if matches!(kind, DECL_PLUGIN_PACKAGE | DECL_PLUGIN_SUBPACKAGES)
                            && let Some(package) = prefix.and_then(|p| p.strip_suffix(b"."))
                        {
                            let off = (package.as_ptr() as usize - src.as_ptr() as usize) as u32;
                            let package = self.strs.sym(src, off, package.len() as u32);
                            self.st.decls.push(scope, DECL_PLUGIN_PREFIX, package);
                        }
                    }
                    break;
                }
                _ => {}
            }
        }
    }

    fn scan_target(&self, at: u32, prefix: Option<&[u8]>, relative: bool) -> Option<(u8, Token)> {
        let src = self.src;
        let mut next = tokens(src, at);
        (0..24).find(|_| next().kind == K::In)?;
        let head = next();
        let open = next();
        let (kind, name) = if head.kind == K::Name && open.kind == K::Colon {
            let rhs = self.assigned(identifier_hash(head.text(src)), CAPTURE_HINTS)?;
            if rhs.at >= at { return None; }
            let scan = self.sc.scan_inputs.iter().find(|s| s.at == rhs.at)?;
            if scan.kind == DECL_PLUGIN_SIBLINGS && !scan.stems {
                return None;
            }
            (scan.kind, scan.name)
        } else {
            self.enumeration(head, open, next, false)?
        };
        if relative != (kind == DECL_PLUGIN_SIBLINGS) {
            return None;
        }
        if relative && [b"globals".as_slice(), b"locals"].iter().any(|&s| self.scan_api(s).is_some() || !self.scan_visible(s)) {
            return None;
        }
        if matches!(kind, DECL_PLUGIN_DIR | DECL_PLUGIN_TREE)
            && let Some(package) = prefix.and_then(|s| s.strip_suffix(b"."))
        {
            let path = name.text(src);
            let mut parts = package.rsplit(|&b| b == b'.');
            for segment in path.strip_suffix(b"/").unwrap_or(path).rsplit(|&b| b == b'/') {
                let Some(p) = parts.next() else { break };
                if segment != p { return None; }
            }
        }
        Some((kind, name))
    }

    fn enumeration(&self, head: Token, mut open: Token, mut next: impl FnMut() -> Token, saved: bool) -> Option<(u8, Token)> {
        let src = self.src;
        let attr = if open.kind == K::Dot {
            let attr = next();
            open = next();
            Some(attr)
        } else {
            None
        };
        if head.kind != K::Name || open.kind != K::LPar {
            return None;
        }
        let op = self.scan_op(head, attr)?;
        let arg = next();
        if saved && op == Op::Glob && arg.kind == K::Name {
            if !self.path_call(arg, b"join", &mut next)
                || !self.path_call(next(), b"dirname", &mut next)
            {
                return None;
            }
            let file = next();
            if file.text(src) == b"__file__" && self.scan_api(b"__file__").is_none() && self.scan_visible(b"__file__")
                && take(src, &mut next, &[b")", b","])
                && matches!(next().text(src), b"'*.py'" | b"\"*.py\"")
                && take(src, &mut next, &[b")", b")"])
                && end_of_value(next())
            {
                return Some((DECL_PLUGIN_SIBLINGS, file));
            }
            return None;
        }
        if matches!(op, Op::Iter | Op::Walk) && arg.kind == K::Name && next().kind == K::Dot && next().text(src) == b"__path__" {
            // Package lookups use the module's global import table. Do not
            // pick an unrelated package when the name has been reassigned.
            let text = arg.text(src);
            if !self.scan_visible(text) || self.sc.import_names.iter().rev().filter(|&&(r, _, t)| {
                let scope = self.st.imports.scope[r];
                (scope == 0 || scope == self.scope()) && t.text(src) == text
            }).nth(1).is_some() {
                return None;
            }
            let end = next().kind;
            if !matches!(end, K::Comma | K::RPar) || (saved && (end != K::RPar || !end_of_value(next()))) { return None; }
            return Some((if op == Op::Walk { DECL_PLUGIN_SUBPACKAGES } else { DECL_PLUGIN_PACKAGE }, arg));
        }
        let literal = if arg.kind == K::LSqb && matches!(op, Op::Iter | Op::Walk) { next() } else { arg };
        if literal.kind != K::String {
            return None;
        }
        let (start, mut len) = string_content(src, literal)?;
        let mut recursive = op == Op::Walk;
        match op {
            Op::Path => {
                if next().kind != K::RPar || next().kind != K::Dot {
                    return None;
                }
                let method = next().text(src);
                if !matches!(method, b"glob" | b"rglob" | b"iterdir") || next().kind != K::LPar {
                    return None;
                }
                if method != b"iterdir" {
                    let glob = next();
                    if glob.kind != K::String { return None; }
                    let (s, n) = string_content(src, glob)?;
                    let pattern = &src[s as usize..(s + n) as usize];
                    if !matches!(pattern, b"*.py" | b"*" | b"**/*.py") { return None; }
                    recursive = method == b"rglob" || pattern.starts_with(b"**/");
                }
            }
            Op::Glob => {
                let path = &src[start as usize..(start + len) as usize];
                len = path.strip_suffix(b"/*.py")?.len() as u32;
            }
            Op::List => {}
            Op::Walk | Op::Iter if arg.kind == K::LSqb && next().kind == K::RSqb => {}
            _ => return None,
        }
        match next().kind {
            K::RPar if !saved || end_of_value(next()) => {}
            K::Comma if !saved && op != Op::List => {}
            _ => return None,
        }
        let path = &src[start as usize..(start + len) as usize];
        let tail = path.strip_suffix(b"/").unwrap_or(path).rsplit(|&b| b == b'/').next()?;
        if tail.is_empty() || matches!(tail, b".." | b".") || path.contains(&b'\\') {
            return None;
        }
        Some((if recursive { DECL_PLUGIN_TREE } else { DECL_PLUGIN_DIR }, Token { start, len, kind: K::String }))
    }
}
