//! Sparse call arguments for methods that delegate attribute lookup.
//! The dead-code pass joins these hints only along resolved call edges.

use super::*;
use crate::lex::{Lexer, TokenKind as K};

impl<S: StrSink, const FULL: bool> Builder<'_, S, FULL> {
    pub(super) fn forwarded_receiver<'b>(&self, arg: &'b [u8]) -> Option<&'b [u8]> {
        let n = arg.iter().take(MAX_EVIDENCE_STR).take_while(|&&b| is_ident_byte(b)).count();
        if n == 0 || !matches!(self.binding(identifier_hash(&arg[..n])), Binding::Receiver(_)) {
            return None;
        }
        let rest = arg[n..].trim_ascii_start();
        matches!(rest.first(), Some(b',' | b')')).then_some(rest)
    }

    /// A helper can assemble a method name from its second argument, e.g.
    /// dispatch(self, "load", arg) followed by getattr(obj, f"{base}_{name}").
    pub(super) fn receiver_prefix(&mut self, rest: &[u8], scope: Scope) {
        let Some(arg) = rest.strip_prefix(b",") else { return };
        let arg = arg.trim_ascii_start();
        if !matches!(arg.first(), Some(b'\'' | b'"')) {
            return;
        }
        let mut lex = Lexer::new(arg);
        let t = lex.next_token();
        if t.kind != K::String || !matches!(lex.next_token().kind, K::Comma | K::RPar) {
            return;
        }
        if let Some((s, n)) = string_content(arg, t) && (3..=MAX_EVIDENCE_STR as u32).contains(&n)
            && arg[s as usize..(s + n) as usize].iter().copied().all(is_ident_byte)
        {
            let base = (self.src.len() - arg.len()) as u32;
            let stem = self.strs.sym(self.src, base + s, n);
            self.st.decls.push(scope, DECL_GETATTR_PREFIX, stem);
        }
    }

    /// Recognise a bare parameter or an initial parameter separated from the
    /// variable part by an underscore. Leave arbitrary transformations alone.
    pub(super) fn lookup_key(&mut self, scope: Scope, key: Token) {
        let Some(rhs) = self.assigned_value(key) else {
            let sym = self.sym(key);
            self.st.decls.push(scope, DECL_LOOKUP_KEY, sym);
            return;
        };
        let mut lex = Lexer::new(rhs);
        let first = lex.next_token();
        let t = match first.kind {
            K::String if matches!(first.text(rhs), b"'%s_%s'" | b"\"%s_%s\"")
                && lex.next_token().kind == K::Percent && lex.next_token().kind == K::LPar => {
                let name = lex.next_token();
                if lex.next_token().kind != K::Comma { return; }
                name
            }
            K::Name if lex.next_token().kind == K::Plus
                && matches!(lex.next_token().text(rhs), b"'_'" | b"\"_\"")
                && lex.next_token().kind == K::Plus => first,
            K::FStringStart if lex.next_token().kind == K::LBrace => {
                let name = lex.next_token();
                if lex.next_token().kind != K::RBrace || lex.next_token().text(rhs) != b"_" { return; }
                name
            }
            _ => return,
        };
        if t.kind == K::Name {
            let base = (self.src.len() - rhs.len()) as u32;
            let stem = self.strs.ident(self.src, base + t.start, t.len);
            self.st.decls.push(scope, DECL_LOOKUP_STEM, stem);
        }
    }

    /// Only keep candidates starting with a literal or a simple operand.
    pub(super) fn may_format(&self, at: usize) -> bool {
        let rhs = self.src[at..].trim_ascii_start();
        if matches!(rhs, [b'f' | b'F', b'\'' | b'"', ..]) {
            return true;
        }
        let end = rhs.len().min(MAX_EVIDENCE_STR);
        let expr = rhs[..end].split(|b| matches!(b, b'\n' | b'\r' | b';')).next().unwrap_or_default();
        expr.iter().any(|b| matches!(b, b'\'' | b'"')) && expr.iter().any(|b| matches!(b, b'+' | b'%'))
    }

    /// Look at simple positional arguments, e.g. self.fetch(pattern, key).
    /// A starred argument or nested call makes the position ambiguous.
    pub(super) fn forward_key(&mut self, c: &Call<'_>) {
        let scope = self.scope();
        if self.sc.dispatch.last().is_none_or(|d| d.0 != scope) { return; }
        let args = &self.src[c.lpar.start as usize..];
        let mut lex = Lexer::new(args);
        lex.next_token(); // Keep the opening bracket for multiline argument lists.
        let mut receiver = false;
        for slot in DECL_PASS_KEY..DECL_PASS_KEY_END {
            let t = lex.next_token();
            if !matches!(t.kind, K::Name | K::String | K::Int | K::None | K::True | K::False) {
                return;
            }
            let end = lex.next_token().kind;
            if !matches!(end, K::Comma | K::RPar) { return; }
            if t.kind == K::Name {
                let hash = identifier_hash(t.text(args));
                if slot == DECL_PASS_KEY {
                    receiver = matches!(self.binding(hash), Binding::Receiver(_));
                }
                if let Some(&(_, _, rhs)) = self.sc.dispatch.iter().rev().find(|&&(s, h, _)| s == scope && hash == h)
                    && let Some((shape, suffix)) = self.rhs_pattern(rhs)
                {
                    let prefix = match shape {
                        NameShape::Prefix(s, n) if n > 0 => Some((s, n)),
                        _ => None,
                    };
                    if prefix.is_some() || suffix.is_some() {
                        let name = self.sym(*c.names.last().expect("named call"));
                        if receiver && slot == DECL_PASS_KEY + 1 {
                            self.st.decls.push(scope, DECL_PASS_BOTH, name);
                            self.lookup_affixes(scope, prefix, suffix);
                        }
                        if matches!(c.receiver, Receiver::SelfAttr | Receiver::ClsAttr)
                            && matches!(self.binding(identifier_hash(self.text(c.names[0]))), Binding::Receiver(_))
                        {
                            self.st.decls.push(scope, slot, name);
                            self.lookup_affixes(scope, prefix, suffix);
                        }
                    }
                }
            }
            if end != K::Comma { return; }
        }
    }
}
