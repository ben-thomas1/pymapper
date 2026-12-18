//! Literal module loads and bounded import evidence from code passed to exec.
//! Never evaluate source or let synthetic imports bind names in the caller.

use super::events::{Import, LoadSource, Pos, Visitor};
use super::facts::string_content;
use super::parser::Parser;
use super::typing::Binding;
use crate::lex::{Lexer, Token, TokenKind as K};

const MAX_CODE: usize = 4096;

/// Save only the location of a literal containing an import. It becomes
/// evidence only if a later exec receives this binding.
pub(super) fn snippet(src: &[u8], start: u32, end: u32) -> Option<Token> {
    let val = src.get(start as usize..end as usize)?.trim_ascii();
    if val.len() > MAX_CODE || !matches!(val.first(), Some(b'\'' | b'"' | b'f' | b'F' | b'r' | b'R'))
        || !val.windows(6).any(|s| s == b"import")
    {
        return None;
    }
    let base = (val.as_ptr() as usize - src.as_ptr() as usize) as u32;
    let mut lexer = Lexer::new(val);
    let first = lexer.next_token();
    if first.kind == K::String && first.end() as usize == val.len() {
        let (s, len) = string_content(val, first)?;
        return Some(Token { start: base + s, len, kind: K::String });
    }
    if first.kind == K::FStringStart {
        let mut part = lexer.next_token();
        if part.kind == K::FStringMiddle {
            part.start += base;
            let next = lexer.next_token();
            if next.kind == K::FStringEnd {
                if next.end() as usize != val.len() {
                    return None;
                }
                part.kind = K::String;
            }
            return Some(part);
        }
    }
    None
}

impl<V: Visitor> Parser<'_, V> {
    /// Called on a named call's opening parenthesis. The first argument must
    /// be a whole literal, not the prefix of concatenation or interpolation.
    pub(super) fn literal_call(&mut self) {
        if self.chain.len() > 2 || self.typing.bindings.len() > 64 {
            return;
        }
        let mut first = self.peek(1);
        if !matches!(first.kind, K::String | K::FStringStart | K::Name)
            || (first.kind == K::Name && first.text(self.src) != b"name" && !self.chain.last().is_some_and(|t| t.text(self.src) == b"exec"))
        {
            return;
        }
        let binding = match self.chain.as_slice() {
            [n] => self.typing.lookup(n.text(self.src)),
            [m, n] => match n.text(self.src) {
                b"import_module" if self.typing.lookup(m.text(self.src)) == Binding::ImportLib => Binding::ImportModule,
                b"__import__" if self.typing.lookup(m.text(self.src)) == Binding::Builtins => Binding::ImportBuiltin,
                b"exec" if self.typing.lookup(m.text(self.src)) == Binding::Builtins => Binding::Execute,
                _ => return,
            },
            _ => return,
        };
        match binding {
            Binding::ImportModule | Binding::ImportBuiltin => {
                if first.kind == K::Name && first.text(self.src) == b"name" && self.kind(2) == K::Equal {
                    first = self.peek(3);
                }
                let (start, len, end) = if first.kind == K::String {
                    let Some((s, len)) = string_content(self.src, first) else { return };
                    if self.src[first.start as usize..s as usize].iter().any(|b| b.eq_ignore_ascii_case(&b'b')) {
                        return;
                    }
                    (s, len, first.end())
                } else if first.kind == K::FStringStart && self.kind(2) == K::FStringMiddle && self.kind(3) == K::FStringEnd {
                    let part = self.peek(2);
                    (part.start, part.len, self.peek(3).end())
                } else {
                    return;
                };
                let rest = self.src[end as usize..].trim_ascii_start();
                if len == 0 || len > 256 || !matches!(rest.first(), Some(b')' | b',')) {
                    return;
                }
                if self.levels.len() > 1 && comprehension_target(rest, self.chain[0].text(self.src), None, self.levels.len()) {
                    return;
                }
                let mut parts = [first; 32];
                let mut n = 0;
                let mut at = start;
                for part in self.src[start as usize..(start + len) as usize].split(|&b| b == b'.') {
                    if n == parts.len() || part.is_empty() || part[0].is_ascii_digit()
                        || !part.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b >= 0x80)
                    {
                        return;
                    }
                    parts[n] = Token { kind: K::Name, start: at, len: part.len() as u32 };
                    at = at.saturating_add(part.len() as u32 + 1);
                    n += 1;
                }
                let pos = self.pos(start);
                let module = Token { start, len, kind: K::Name };
                let result = if binding == Binding::ImportBuiltin {
                    match builtin_result(rest) {
                        BuiltinResult::Top => Some(parts[0]),
                        BuiltinResult::Full => Some(module),
                        BuiltinResult::Unknown => None,
                        BuiltinResult::Relative => return,
                    }
                } else {
                    Some(module)
                };
                let source = LoadSource::Literal { head: self.chain[0], result };
                self.v.literal_import(&parts[..n], None, 0, pos, source);
            }
            Binding::Execute => {
                let (start, len, fragment) = if first.kind == K::String && matches!(self.kind(2), K::RPar | K::Comma) {
                    let Some((s, len)) = string_content(self.src, first) else { return };
                    (s, len, false)
                } else if first.kind == K::FStringStart && self.kind(2) == K::FStringMiddle {
                    let part = self.peek(2);
                    let next = self.peek(3);
                    if next.kind == K::FStringEnd && !matches!(self.src[next.end() as usize..].trim_ascii_start().first(), Some(b')' | b',')) {
                        return;
                    }
                    (part.start, part.len, next.kind != K::FStringEnd)
                } else if first.kind == K::Name && matches!(self.kind(2), K::RPar | K::Comma)
                    && let Binding::Snippet(part) = self.typing.lookup(first.text(self.src))
                {
                    (part.start, part.len, part.kind == K::FStringMiddle)
                } else {
                    return;
                };
                if self.levels.len() > 1 {
                    let arg = (first.kind == K::Name).then(|| first.text(self.src));
                    if comprehension_target(&self.src[first.end() as usize..], self.chain[0].text(self.src), arg, self.levels.len()) {
                        return;
                    }
                }
                let pos = self.pos(first.start);
                self.v.generated_code(self.chain[0], start, len, fragment, pos);
            }
            _ => {}
        }
    }
}

enum BuiltinResult {
    Top,
    Full,
    Unknown,
    Relative,
}

/// A dotted __import__ returns the top-level package unless its fourth argument
/// (fromlist) is nonempty. Only absolute module names are supported.
fn builtin_result(rest: &[u8]) -> BuiltinResult {
    use BuiltinResult::*;
    if rest.starts_with(b")") {
        return Top;
    }
    let mut lexer = Lexer::new(&rest[..rest.len().min(MAX_CODE)]);
    let (mut depth, mut arg, mut start) = (0, 0, 0);
    let mut result = Top;
    for _ in 0..128 {
        let t = lexer.next_token();
        match t.kind {
            K::Comma | K::RPar if depth == 0 => {
                let value = rest[start..t.start as usize].trim_ascii();
                if value.starts_with(b"*") {
                    return Unknown;
                }
                let named = |name: &[u8]| value.strip_prefix(name)?.trim_ascii_start().strip_prefix(b"=");
                if !value.is_empty() && named(b"globals").is_none() && named(b"locals").is_none() {
                    let (pos, v) = if let Some(v) = named(b"fromlist") {
                        (3, v.trim_ascii())
                    } else if let Some(v) = named(b"level") {
                        (4, v.trim_ascii())
                    } else {
                        (arg, value)
                    };
                    if pos == 4 && v != b"0" {
                        return Relative;
                    }
                    if pos == 3 {
                        result = match literal_list(v) {
                            Some(true) => Full,
                            Some(false) => Top,
                            None => Unknown,
                        };
                    }
                }
                if t.kind == K::RPar {
                    return result;
                }
                start = t.end() as usize;
                arg += 1;
            }
            K::LPar | K::LSqb | K::LBrace => depth += 1,
            K::RPar | K::RSqb | K::RBrace => depth -= 1,
            K::EndOfFile => break,
            _ => {}
        }
    }
    Unknown
}

fn literal_list(value: &[u8]) -> Option<bool> {
    let mut lexer = Lexer::new(value);
    let first = lexer.next_token();
    let close = match first.kind {
        K::LPar => K::RPar,
        K::LSqb => K::RSqb,
        K::None if first.end() as usize == value.len() => return Some(false),
        K::String if first.end() as usize == value.len() => return Some(string_content(value, first)?.1 != 0),
        _ => return None,
    };
    let mut nonempty = false;
    loop {
        let t = lexer.next_token();
        match t.kind {
            K::String => nonempty = true,
            K::Comma => {}
            k if k == close && t.end() as usize == value.len() => return Some(nonempty),
            _ => return None,
        }
    }
}

/// The result expression of a comprehension precedes its target. Look ahead
/// only for literal loaders inside brackets, with bounded work even on bad input.
pub(super) fn comprehension_target(rest: &[u8], head: &[u8], arg: Option<&[u8]>, levels: usize) -> bool {
    let mut lexer = Lexer::new(&rest[..rest.len().min(MAX_CODE)]);
    let mut depth = levels;
    let mut target = false;
    for _ in 0..128 {
        let t = lexer.next_token();
        match t.kind {
            K::EndOfFile => break,
            K::LPar | K::LSqb | K::LBrace => depth += 1,
            K::RPar | K::RSqb | K::RBrace => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            K::For if depth < levels => target = true,
            K::In => target = false,
            K::Name if target && (t.text(rest) == head || arg == Some(t.text(rest))) => return true,
            _ => {}
        }
    }
    false
}

/// Use the existing statement parser to avoid accepting imports in strings,
/// comments or unrelated text. The inner visitor ignores nested exec calls.
pub(super) fn embedded(src: &[u8], start: u32, len: u32, fragment: bool, pos: Pos, dst: &mut dyn Visitor) {
    if len as usize > MAX_CODE {
        return;
    }
    let raw = &src[start as usize..(start + len) as usize];
    if !raw.windows(6).any(|s| s == b"import") {
        return;
    }
    // Keep offsets into the original file. Only simple escaped newlines are supported.
    let mut decoded;
    let mut code = raw;
    if raw.contains(&b'\\') {
        decoded = raw.to_vec();
        let mut i = 0;
        while i < decoded.len() {
            if decoded[i] == b'\\' {
                if decoded.get(i + 1) != Some(&b'n') {
                    return;
                }
                decoded[i..i + 2].copy_from_slice(b" \n");
            }
            i += 1;
        }
        code = &decoded;
    }
    if fragment {
        let Some(end) = code.iter().rposition(|&c| c == b';' || c == b'\n') else { return };
        code = &code[..end];
    }
    if code.starts_with(b"\xef\xbb\xbf") {
        return;
    }
    super::parse(code, Embedded { dst, start, pos, last_keyword: None });
}

struct Embedded<'a> {
    dst: &'a mut dyn Visitor,
    start: u32,
    pos: Pos,
    last_keyword: Option<u32>,
}

impl Visitor for Embedded<'_> {
    fn import(&mut self, i: &Import<'_>) {
        if i.module.is_empty() && i.level == 0 || i.module.len() > 32 || i.star {
            return;
        }
        let mut parts = [i.keyword; 32];
        let outer = |mut t: Token| {
            t.start += self.start;
            t
        };
        for (dst, &src) in parts.iter_mut().zip(i.module) {
            *dst = outer(src);
        }
        let continuation = self.last_keyword.replace(i.keyword.start) == Some(i.keyword.start);
        let source = LoadSource::Generated { continuation };
        self.dst.literal_import(&parts[..i.module.len()], i.name.map(outer), i.level.min(255) as u8, self.pos, source);
    }
}
