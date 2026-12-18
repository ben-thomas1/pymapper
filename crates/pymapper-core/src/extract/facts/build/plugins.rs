//! A plugin scan needs both a recognised enumeration and a module loader
//! consuming its loop variable. Only re-lex the short header and first
//! argument at such a loader, never the body or an ordinary loop.

use super::*;
use crate::lex::{Lexer, TokenKind as K};

#[derive(Clone, Copy, Debug)]
pub(super) struct Api {
    pub(super) scope: Scope,
    binding: Token,
    module: Token,
    name: Option<Token>,
}

#[derive(PartialEq, Eq)]
enum Op { Load, List, Glob, Path, Iter, Walk }

impl<S: StrSink, const FULL: bool> Builder<'_, S, FULL> {
    pub(super) fn scan_shadow(&mut self, binding: Token) {
        let scope = self.scope();
        let src = self.src;
        self.sc.scan_apis.retain(|a| a.scope != scope || a.binding.text(src) != binding.text(src));
    }

    pub(super) fn scan_import(&mut self, i: &Import<'_>, binding: Token) {
        self.scan_shadow(binding);
        let scope = self.scope();
        let src = self.src;
        if i.level == 0 && let [module] = i.module && self.cur & B_TC == 0
            && matches!(module.text(src), b"importlib" | b"os" | b"glob" | b"pathlib" | b"pkgutil")
            && self.sc.scan_apis.len() < 32
        {
            self.sc.scan_apis.push(Api { scope, binding, module: *module, name: i.name });
        }
    }

    fn scan_op(&self, head: Token, attr: Option<Token>) -> Option<Op> {
        let text = head.text(self.src);
        let visible = || self.binding(identifier_hash(text)) == Binding::Visible && !self.lambda_local(head);
        if text == b"__import__" && attr.is_none() {
            return visible().then_some(Op::Load);
        }
        let api = self.sc.scan_apis.iter().rev().find(|a| {
            a.binding.text(self.src) == text && (a.scope == 0 || a.scope == self.scope())
        })?;
        if !visible() { return None; }
        let name = match (api.name, attr) {
            (None, Some(n)) | (Some(n), None) => n,
            _ => return None,
        };
        match (api.module.text(self.src), name.text(self.src)) {
            (b"importlib", b"import_module") => Some(Op::Load),
            (b"os", b"listdir" | b"scandir") => Some(Op::List),
            (b"glob", b"glob" | b"iglob") => Some(Op::Glob),
            (b"pathlib", b"Path") => Some(Op::Path),
            (b"pkgutil", b"iter_modules") => Some(Op::Iter),
            (b"pkgutil", b"walk_packages") => Some(Op::Walk),
            _ => None,
        }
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
        let start = c.lpar.end() as usize;
        let arg = &src[start..src.len().min(start + 512)];
        let mut lx = Lexer::new(arg);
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
                    if let Some((kind, name)) = self.scan_target(at, prefix) {
                        let sym = self.strs.sym(src, name.start, name.len);
                        self.st.decls.push(scope, kind, sym);
                    }
                    break;
                }
                _ => {}
            }
        }
    }

    fn scan_target(&self, at: u32, prefix: Option<&[u8]>) -> Option<(u8, Token)> {
        let src = self.src;
        let from = at as usize;
        let mut lx = Lexer::new(&src[from..src.len().min(from + 512)]);
        let mut next = || {
            let mut t = lx.next_token();
            t.start += at;
            t
        };
        (0..24).find(|_| next().kind == K::In)?;
        let head = next();
        let mut open = next();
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
        if matches!(op, Op::Iter | Op::Walk) && arg.kind == K::Name && next().kind == K::Dot
            && next().text(src) == b"__path__" && matches!(next().kind, K::Comma | K::RPar)
        {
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
                if !matches!(next().kind, K::RPar | K::Comma) { return None; }
            }
            Op::List if next().kind == K::RPar => {}
            Op::Walk | Op::Iter if arg.kind == K::LSqb && next().kind == K::RSqb => {}
            _ => return None,
        }
        let path = &src[start as usize..(start + len) as usize];
        let tail = path.strip_suffix(b"/").unwrap_or(path).rsplit(|&b| b == b'/').next()?;
        if tail.is_empty() || matches!(tail, b".." | b".") || path.contains(&b'\\') {
            return None;
        }
        if let Some(package) = prefix.and_then(|s| s.strip_suffix(b".")) {
            let mut parts = package.rsplit(|&b| b == b'.');
            for segment in path.strip_suffix(b"/").unwrap_or(path).rsplit(|&b| b == b'/') {
                let Some(p) = parts.next() else { break };
                if segment != p { return None; }
            }
        }
        Some((if recursive { DECL_PLUGIN_TREE } else { DECL_PLUGIN_DIR }, Token { start, len, kind: K::String }))
    }
}
