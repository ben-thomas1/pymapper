//! Bounded lookahead at dictionary dispatch and namespace enumeration sites.

use super::*;
use crate::lex::{Lexer, TokenKind as K};

/// A loop over a module's dictionary. Only consumption of a value as a
/// callable or an explicit subclass test makes this registration evidence.
#[derive(Debug)]
pub(super) struct Scan {
    depth: usize,
    scope: Scope,
    variable: u32,
    receiver: Token,
    kind: u8,
    subclass: Option<Token>,
    invoked: bool,
}

fn tokens(src: &[u8], start: u32) -> impl FnMut() -> Token + '_ {
    let mut lx = Lexer::new(&src[start as usize..]);
    move || {
        let mut token = lx.next_token();
        token.start += start;
        token
    }
}

#[derive(Clone, Copy)]
enum Namespace {
    Globals,
    Locals,
    Object(Token),
}

impl<S: StrSink, const FULL: bool> Builder<'_, S, FULL> {
    /// Decorator registration through the caller's local binding of the
    /// decorated function's name. Other frame inspection gives no evidence.
    pub(super) fn caller_lookup(&mut self, open: Token) {
        let src = self.src;
        let mut next = tokens(src, open.start);
        next();
        let caller = match next().text(src) {
            b")" => next().kind == K::Dot && next().text(src) == b"f_back",
            b"1" => next().kind == K::RPar,
            _ => false,
        };
        if !caller || next().kind != K::Dot || next().text(src) != b"f_locals" {
            return;
        }
        match next().kind {
            K::LSqb => {}
            K::Dot if next().text(src) == b"get" && next().kind == K::LPar => {}
            _ => return,
        }
        let key = next();
        if key.kind != K::Name {
            return;
        }
        let by_name = if next().kind == K::Dot {
            next().text(src) == b"__name__"
        } else if let Some(rhs) = self.assigned_value(key) {
            let mut value = tokens(rhs, 0);
            value().kind == K::Name && value().kind == K::Dot && value().text(rhs) == b"__name__"
                && matches!(value().kind, K::Newline | K::Semi | K::EndOfFile)
        } else {
            false
        };
        if by_name {
            let key = self.sym(key);
            self.st.decls.push(self.scope(), DECL_FRAME_NAME, key);
        }
    }

    /// Inspect `globals()`, `locals()`, `vars(m)` or `m.__dict__`.
    pub(super) fn namespace(&mut self, receiver: Token, start: Token) {
        let src = self.src;
        let scope = self.scope();
        let mut next = tokens(src, start.start);
        next();
        let namespace = if start.kind == K::LPar {
            let arg = next();
            match arg.kind {
                K::RPar if scope == 0 || receiver.text(src) == b"globals" => Namespace::Globals,
                K::RPar => Namespace::Locals,
                K::Name if receiver.text(src) == b"vars" && next().kind == K::RPar => Namespace::Object(arg),
                _ => return,
            }
        } else {
            Namespace::Object(receiver)
        };
        match next().kind {
            K::LSqb => {}
            K::Dot => {
                let method = next();
                if next().kind != K::LPar {
                    return;
                }
                match method.text(src) {
                    b"get" | b"pop" => {}
                    b"values" | b"items" => {
                        let (kind, receiver) = match namespace {
                            Namespace::Object(t) => (DECL_DICTIONARY, t),
                            Namespace::Globals => (DECL_GLOBAL_LOOKUP, receiver),
                            Namespace::Locals => return,
                        };
                        if let Some(&(depth, s, variable, _)) = self.sc.for_names.last()
                            && depth == self.sc.blocks.len() && s == scope
                        {
                            self.sc.scans.push(Scan { depth, scope, variable, receiver, kind, subclass: None, invoked: false });
                        }
                        return;
                    }
                    _ => return,
                }
            }
            _ => {
                if matches!(namespace, Namespace::Globals) {
                    self.file_flags |= file_flags::OPEN_NAMESPACE;
                }
                return;
            }
        }

        // Reuse the getattr classifier for constants, computed keys and saved names.
        let mut key = Getattr { arg: 1, ..Getattr::default() };
        let mut literal = u32::MAX;
        let mut complete = false;
        for _ in 0..32 {
            let token = next();
            if matches!(token.kind, K::EndOfFile | K::Newline | K::Semi) {
                return;
            }
            if token.kind == K::String {
                literal = token.start;
            }
            if token.kind == K::Name && key.shape == NameShape::Start
                && let Some((shape, suffix)) = self.saved_pattern(token)
            {
                key.shape = shape;
                key.suffix = suffix;
                continue;
            }
            if step_getattr(&mut key, src, token) {
                if token.kind == K::RSqb && next().kind == K::Equal {
                    self.namespace_key = literal;
                    return;
                }
                complete = true;
                break;
            }
        }
        if !complete {
            return;
        }
        if let NameShape::Const(s, l) = key.shape {
            if l == 0 || l as usize > MAX_EVIDENCE_STR || !src[s as usize..(s + l) as usize].iter().all(|&b| is_ident_byte(b)) {
                return;
            }
            self.namespace_key = literal;
            let name = self.strs.sym(src, s, l);
            match namespace {
                Namespace::Globals => self.st.decls.push(scope, DECL_GLOBAL_READ, name),
                Namespace::Locals => self.st.decls.push(scope, DECL_VALUE, name),
                Namespace::Object(t) => {
                    self.module_member(&[t], Token { start: s, len: l, kind: K::Name });
                    let owner = self.sym(t);
                    self.st.decls.push(scope, DECL_DICTIONARY, owner);
                    self.st.decls.push(scope, DECL_DICT_KEY, name)
                }
            };
            return;
        }
        let prefix = if let NameShape::Prefix(s, l) = key.shape { Some((s, l)) } else { None };
        let (kind, target) = match namespace {
            Namespace::Object(t) => (DECL_DICTIONARY, self.receiver_alias(t).unwrap_or(t)),
            Namespace::Globals if prefix.is_some() || key.suffix.is_some() => (DECL_GLOBAL_LOOKUP, receiver),
            Namespace::Globals => {
                self.file_flags |= file_flags::OPEN_NAMESPACE;
                return;
            }
            Namespace::Locals => return,
        };
        let owner = self.sym(target);
        self.st.decls.push(scope, kind, owner);
        self.lookup_affixes(scope, prefix, key.suffix);
    }

    pub(super) fn scan_call(&mut self, c: &Call<'_>) {
        let Some(name) = c.names.last() else { return };
        let src = self.src;
        let scope = self.scope();
        let method = name.text(src);
        let sub = method == b"issubclass" && c.names.len() == 1;
        let mut next = tokens(src, c.lpar.start);
        let variable = if sub || matches!(method, b"register" | b"append" | b"add") {
            next();
            let arg = next();
            if arg.kind != K::Name {
                return;
            }
            arg
        } else if c.names.len() == 1 {
            *name
        } else {
            return;
        };
        let hash = identifier_hash(variable.text(src));
        let Some(scan) = self.sc.scans.iter_mut().rev().find(|v| v.scope == scope && v.variable == hash) else { return };
        if !sub && (method == variable.text(src) || matches!(next().kind, K::Comma | K::RPar)) {
            scan.invoked = true;
        } else if sub && next().kind == K::Comma {
            let mut base = next();
            if base.text(src) == scan.receiver.text(src) && next().kind == K::Dot {
                base = next();
            }
            if base.kind == K::Name {
                scan.subclass = Some(base);
            }
        }
    }

    pub(super) fn finish_scan(&mut self) {
        while self.sc.scans.last().is_some_and(|s| s.depth == self.sc.blocks.len()) {
            let scan = self.sc.scans.pop().expect("loop scan");
            if scan.subclass.is_some() || scan.invoked {
                let owner = self.sym(scan.receiver);
                self.st.decls.push(scan.scope, scan.kind, owner);
                if let Some(t) = scan.subclass {
                    let base = self.sym(t);
                    self.st.decls.push(scan.scope, DECL_SCAN_BASE, base);
                }
            }
        }
    }
}
