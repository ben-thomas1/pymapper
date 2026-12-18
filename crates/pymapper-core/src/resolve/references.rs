//! Exact sites for values passed, stored or returned. A check only needs
//! sparse name evidence. An impact query reopens candidate files on demand
//! instead of retaining every name token in the index.

use std::io;

use super::calls::{Names, Tables};
use super::lookup::{Cx, Locals, Val};
use super::{Confidence, Imports, ResolvedCalls};
use crate::extract::events::{Assign, Call, Decorator, Def, DefKind, End, StringRole, Visitor};
use crate::extract::facts::{ValueKind, annotation_names, identifier};
use crate::extract::lines::LineCursor;
use crate::index::{FileId, Index, NodeId};
use crate::intern::{FxHashSet, Sym};
use crate::lex::Token;
use crate::roots::Origin;

/// A read of the requested definition, independently of whether it is called.
#[derive(Clone, Copy, Debug)]
pub struct ValueReference {
    pub owner: NodeId,
    pub file: FileId,
    pub line: u32,
    /// One-based byte column as in call site output.
    pub col: u32,
    pub confidence: Confidence,
}

impl ResolvedCalls {
    /// Resolve non-call reads of one definition using the call resolver's
    /// lexical scopes, import bindings and receiver hints. Reads source from
    /// disk and requires the same project snapshot as the index.
    pub fn references(&self, ix: &Index, imp: &Imports, target: NodeId, min: Confidence) -> io::Result<Vec<ValueReference>> {
        if !ix.kind(target).is_def() {
            return Ok(Vec::new());
        }
        let tables = Tables::new(ix);
        let cx = Cx { ix, imp, classes: self.classes(), tables: &tables, names: Names::new(ix) };
        let mut loc = Locals::default();
        let mut out = Vec::new();
        let mut aliases = FxHashSet::default();
        let imports = &ix.facts().imports;
        for f in 0..ix.file_count() {
            if ix.file_origin(f) != Origin::FirstParty {
                continue;
            }
            let ff = ix.file_facts(f);
            let view = ix.file_view(f);
            aliases.clear();
            aliases.insert(ix.name_sym(target));
            for row in ff.imports.range() {
                if imp.target(row) == Some(target) && let Some(local) = imports.alias[row].or(imports.name[row]) {
                    aliases.insert(local);
                }
            }
            if !aliases.iter().any(|&a| view.has_evidence(ix.str(a))) {
                continue;
            }
            let b = &ix.facts().bindings;
            for row in ff.bindings.range() {
                if b.target_len[row] == 1 && b.value_kind(row) == ValueKind::Name
                    && let Some(last) = view.binding_value(row).last() && aliases.contains(last)
                {
                    aliases.insert(b.target[row]);
                }
            }
            let path = ix.file_path(f);
            let src = crate::extract::notebook::read_source(path).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
            let reads = crate::extract::parse(&src, Reads {
                ix, src: &src, aliases: &aliases, scopes: vec![0], defs: 1,
                sites: Vec::new(), lambda: Vec::new(), comprehensions: Vec::new(),
            });
            if reads.defs != ff.defs.len || src.len() != ix.facts().defs.end[ff.defs.start as usize] as usize {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{} changed during analysis", path.display())));
            }
            if reads.sites.is_empty() {
                continue;
            }
            loc.build(ix, f);
            let mut lines = LineCursor::new(&src);
            for site in reads.sites {
                let scope = site.scope;
                let name = site.name;
                let r = match site.base {
                    Base::Bare => cx.name(&loc, f, scope, name, 0),
                    Base::Result(base) => cx.result_attr(&loc, f, scope, base, &[name], None),
                    Base::Name(base) => {
                        if matches!(ix.str(base), b"self" | b"cls") && let Some(c) = cx.self_class(f, scope) {
                            cx.class_attr(&loc, c, name, ix.str(base) == b"self", 0, 0)
                        } else {
                            cx.chain(&loc, f, scope, &[base, name], 0)
                        }
                    }
                };
                if r.conf <= min && matches!(r.val, Val::Def(v) if v == target) {
                    let pos = lines.pos(site.at);
                    out.push(ValueReference { owner: ix.def_node(f, scope), file: f, line: pos.line, col: pos.col + 1, confidence: r.conf });
                }
            }
        }
        Ok(out)
    }
}

enum Base {
    Bare,
    Name(Sym),
    Result(Sym),
}

struct Site {
    at: u32,
    scope: u32,
    name: Sym,
    base: Base,
}

struct Reads<'a> {
    ix: &'a Index,
    src: &'a [u8],
    aliases: &'a FxHashSet<Sym>,
    scopes: Vec<u32>,
    defs: u32,
    sites: Vec<Site>,
    lambda: Vec<(Vec<Sym>, bool)>,
    comprehensions: Vec<(u32, Sym)>,
}

impl Reads<'_> {
    fn symbol(&self, t: Token) -> Option<Sym> {
        self.ix.strings().get(&identifier(t.text(self.src)))
    }

    fn shadowed(&self, name: Sym) -> bool {
        self.lambda.iter().any(|(args, body)| *body && args.contains(&name))
            || self.comprehensions.iter().any(|&(_, n)| n == name)
    }

    fn read(&mut self, t: Token, base: Base) {
        let Some(name) = self.symbol(t).filter(|s| self.aliases.contains(s)) else { return };
        let head = match base { Base::Bare => name, Base::Name(n) | Base::Result(n) => n };
        if self.shadowed(head) {
            return;
        }
        self.sites.push(Site { at: t.start, scope: *self.scopes.last().expect("module"), name, base });
    }

    fn remove_callee(&mut self, names: &[Token]) {
        if let (Some(site), Some(t)) = (self.sites.last(), names.last()) && site.at == t.start {
            self.sites.pop();
        }
    }
}

impl Visitor for Reads<'_> {
    fn def_enter(&mut self, _: &Def<'_>) {
        self.scopes.push(self.defs);
        self.defs += 1;
    }

    fn def_exit(&mut self, _: DefKind, _: End) {
        self.scopes.pop();
    }

    fn name(&mut self, t: Token) {
        self.read(t, Base::Bare);
    }

    fn target_name(&mut self, _: Token) {}

    fn type_call_visible(&self, head: Token) -> bool {
        self.lambda.is_empty() || !self.symbol(head).is_some_and(|name| self.shadowed(name))
    }

    fn string_in(&mut self, t: Token, role: StringRole) {
        if role == StringRole::Annotation {
            annotation_names(self.src, t, |name, receiver| match receiver {
                Some(base) => self.attribute_of(name, Some(base)),
                None => self.name(name),
            });
        }
    }

    fn attribute_of(&mut self, t: Token, base: Option<Token>) {
        if let Some(s) = base.and_then(|b| self.symbol(b)) {
            self.read(t, Base::Name(s));
        }
    }

    fn result_attribute(&mut self, t: Token, callee: Token) {
        if let Some(s) = self.symbol(callee) {
            self.read(t, Base::Result(s));
        }
    }

    fn call(&mut self, call: &Call<'_>) {
        self.remove_callee(call.names);
    }

    fn decorator(&mut self, dec: &Decorator<'_>) {
        self.remove_callee(dec.names);
    }

    fn assign(&mut self, a: &Assign<'_>) {
        if let Some(t) = a.target.last() && let Ok(i) = self.sites.binary_search_by_key(&t.start, |r| r.at) {
            self.sites.remove(i);
        }
    }

    fn lambda_enter(&mut self, _: Token) {
        self.lambda.push((Vec::new(), false));
    }

    fn lambda_param(&mut self, name: Token) {
        if let Some(n) = self.symbol(name) && let Some((args, _)) = self.lambda.last_mut() {
            args.push(n);
        }
    }

    fn lambda_body(&mut self) {
        if let Some((_, body)) = self.lambda.last_mut() {
            *body = true;
        }
    }

    fn lambda_exit(&mut self, _: u32) {
        self.lambda.pop();
    }

    fn comp_target(&mut self, name: Token, start: u32) {
        if let Some(n) = self.symbol(name) {
            // In source order the result expression precedes its binding.
            let from = self.sites.partition_point(|s| s.at < start);
            self.sites.extract_if(from.., |s| match s.base {
                Base::Bare => s.name == n,
                Base::Name(base) | Base::Result(base) => base == n,
            }).for_each(drop);
            self.comprehensions.push((start, n));
        }
    }

    fn comp_end(&mut self, start: u32) {
        while self.comprehensions.last().is_some_and(|&(s, _)| s == start) {
            self.comprehensions.pop();
        }
    }
}
