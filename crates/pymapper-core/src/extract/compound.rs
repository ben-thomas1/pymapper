//! Compound statements: if/while/for/try/with (match is in `soft.rs`).
//!
//! Header expression events are emitted before the clause's `block_enter`
//! (the header is evaluated outside the clause body).

use super::events::{Block, BlockKind, DiagKind, IfCond, Visitor};
use super::expr::{S_AS, S_CAPTURE, S_COLON, S_COMMA, S_IN, Shape, Stop};
use super::parser::Parser;
use super::typing::{Binding, Typing, atom, reference};
use crate::lex::{Token, TokenKind as K};

impl Block<'static> {
    pub(super) const fn new(kind: BlockKind, keyword: Token) -> Self {
        Block {
            kind,
            keyword,
            pos: super::events::Pos { line: 0, col: 0 },
            is_async: false,
            cond: IfCond::Other,
            star: false,
            catches_import: false,
            except_names: &[],
            irrefutable: false,
            guarded: false,
        }
    }
}

impl<V: Visitor> Parser<'_, V> {
    /// `if`/`while`/`for`/`try`/`with`, optionally after `async`.
    pub(super) fn compound(&mut self) {
        let is_async = self.eat(K::Async).is_some();
        match self.kind(0) {
            K::If => self.if_stmt(),
            K::While => self.while_stmt(),
            K::For => self.for_stmt(is_async),
            K::Try => self.try_stmt(),
            K::With => self.with_stmt(is_async),
            _ => unreachable!("compound() called on a non-compound token"),
        }
    }

    /// Emits `block_enter`, parses the suite, emits `block_exit`.
    /// `Except` blocks take their names from `self.names`.
    pub(super) fn clause(&mut self, b: Block<'static>) {
        self.clause_ex(b, false);
    }

    pub(super) fn clause_ex(&mut self, b: Block<'static>, last_case: bool) {
        let pos = self.pos(b.keyword.start);
        let names: &[Token] = if b.kind == BlockKind::Except { &self.names } else { &[] };
        self.v.block_enter(&Block { pos, except_names: names, ..b });
        let outer = self.typing.bindings.len();
        self.suite();
        if b.cond == IfCond::TypeChecking {
            self.typing.bindings.truncate(outer);
        }
        let end = self.end_here();
        self.v.block_exit(b.kind, end, last_case);
    }

    /// `if`/`elif` condition up to (not including) the `:`.
    fn if_condition(&mut self) -> IfCond {
        self.tgt.clear();
        let shape = self.expr(S_COLON | S_CAPTURE);
        if self.def_depth == 1 && let [a, eq, b] = *self.tgt && eq.kind == K::EqEqual {
            match (a.kind, b.kind) {
                (K::Name, K::String) => self.v.name_guard(a, b),
                (K::String, K::Name) => self.v.name_guard(b, a),
                _ => {}
            }
        }
        match shape {
            Shape::Name | Shape::Other => condition(self.src, &self.typing, &self.tgt, 0),
            _ => IfCond::Other,
        }
    }

    fn if_stmt(&mut self) {
        let kw = self.bump();
        let cond = self.if_condition();
        let mut type_only = cond == IfCond::NotTypeChecking;
        self.header_colon();
        self.clause(Block { cond, ..Block::new(BlockKind::If, kw) });
        loop {
            match self.kind(0) {
                K::Elif => {
                    let kw = self.bump();
                    let cond = self.if_condition();
                    let cond = if type_only { IfCond::TypeChecking } else { cond };
                    type_only |= cond == IfCond::NotTypeChecking;
                    self.header_colon();
                    self.clause(Block { cond, ..Block::new(BlockKind::Elif, kw) });
                }
                K::Else => {
                    let kw = self.bump();
                    self.header_colon();
                    let cond = if type_only { IfCond::TypeChecking } else { IfCond::Other };
                    self.clause(Block { cond, ..Block::new(BlockKind::IfElse, kw) });
                    return;
                }
                _ => return,
            }
        }
    }

    /// Optional `else:` of a loop.
    fn loop_else(&mut self) {
        if let Some(kw) = self.eat(K::Else) {
            self.header_colon();
            self.clause(Block::new(BlockKind::LoopElse, kw));
        }
    }

    fn while_stmt(&mut self) {
        let kw = self.bump();
        self.expr(S_COLON);
        self.header_colon();
        self.clause(Block::new(BlockKind::While, kw));
        self.loop_else();
    }

    fn for_stmt(&mut self, is_async: bool) {
        let kw = self.bump();
        self.targets(kw, S_IN | S_COLON);
        if self.eat(K::In).is_none() {
            self.diag(DiagKind::UnexpectedToken);
        }
        self.expr(S_COLON);
        self.header_colon();
        self.clause(Block { is_async, ..Block::new(BlockKind::For, kw) });
        self.loop_else();
    }

    fn try_stmt(&mut self) {
        let kw = self.bump();
        self.header_colon();
        self.clause(Block::new(BlockKind::Try, kw));
        let mut handled = false;
        while self.at(K::Except) {
            let kw = self.bump();
            let star = self.eat(K::Star).is_some();
            self.names.clear();
            let mut catches = Binding::BroadError;
            if !self.at(K::Colon) {
                // PEP 758 (3.14): `except A, B:` is a tuple of types. (The
                // identical Python 2 `except E, name:` is read the same way.)
                catches = self.except_type();
                if let Some(as_kw) = self.eat(K::As) {
                    self.targets(as_kw, S_COLON);
                }
            }
            self.header_colon();
            // The first matching handler wins. A broad catch does not signal
            // an optional dependency, but makes a later import catch unreachable.
            let catches_import = !handled && catches == Binding::ImportError;
            handled |= catches != Binding::Other;
            self.clause(Block { star, catches_import, ..Block::new(BlockKind::Except, kw) });
        }
        if let Some(kw) = self.eat(K::Else) {
            self.header_colon();
            self.clause(Block::new(BlockKind::TryElse, kw));
        }
        if let Some(kw) = self.eat(K::Finally) {
            self.header_colon();
            self.clause(Block::new(BlockKind::Finally, kw));
        }
    }

    fn with_stmt(&mut self, is_async: bool) {
        let kw = self.bump();
        if self.at(K::LPar) && self.parenthesized_with_items() {
            self.bump();
            self.with_items(S_COMMA | S_AS);
            if self.eat(K::RPar).is_none() {
                self.diag(DiagKind::UnexpectedToken);
            }
        } else {
            self.with_items(S_COMMA | S_AS | S_COLON);
        }
        self.header_colon();
        self.clause(Block { is_async, ..Block::new(BlockKind::With, kw) });
    }

    /// `item [as target], ...` up to a token that is not `,`.
    fn with_items(&mut self, stop: Stop) {
        loop {
            self.expr(stop);
            if let Some(as_kw) = self.eat(K::As) {
                self.targets(as_kw, stop & !S_AS);
            }
            if self.eat(K::Comma).is_none() {
                return;
            }
        }
    }
}

/// Restrict guard recognition to grouped names, boolean combinations and the
/// main comparison. Calls, tuples and conditional expressions are opaque.
fn condition(src: &[u8], typing: &Typing<'_>, tokens: &[Token], depth: u8) -> IfCond {
    use IfCond::*;
    let flag = |name: Token, attr: Option<Token>| {
        let n = name.text(src);
        match attr {
            None => typing.lookup(n) == Binding::Flag,
            Some(a) => typing.dotted(n, a.text(src)) == Binding::Flag,
        }
    };
    if let Some((n, attr)) = reference(tokens) {
        return if flag(n, attr) { TypeChecking } else { Other };
    }
    // Bound work and stack even for malformed or adversarial inputs.
    if tokens.is_empty() || depth == 32 {
        return Other;
    }
    let mut level = 0u32;
    let mut split = None;
    let mut grouped = tokens[0].kind == K::LPar;
    for (i, t) in tokens.iter().enumerate() {
        match t.kind {
            K::LPar | K::LSqb | K::LBrace => level += 1,
            K::RPar | K::RSqb | K::RBrace => {
                level = level.saturating_sub(1);
                if level == 0 && i + 1 < tokens.len() {
                    grouped = false;
                }
            }
            _ if level > 0 => {}
            K::If | K::Lambda | K::Comma | K::ColonEqual => return Other,
            K::Or => split = Some((i, K::Or)),
            K::And if !matches!(split, Some((_, K::Or))) => split = Some((i, K::And)),
            K::EqEqual | K::NotEqual | K::Is if split.is_none() => split = Some((i, t.kind)),
            _ => {}
        }
    }
    let sub = |t: &[Token]| condition(src, typing, t, depth + 1);
    if grouped && level == 0 && tokens.last().is_some_and(|t| t.kind == K::RPar) {
        return sub(&tokens[1..tokens.len() - 1]);
    }
    if let Some((i, op @ (K::And | K::Or))) = split {
        let (l, r) = (&tokens[..i], &tokens[i + 1..]);
        // Only discard neutral literals. A standalone `if False` is not a typing guard.
        let neutral = if op == K::And { K::True } else { K::False };
        if atom(l).is_some_and(|t| t.kind == neutral) {
            return sub(r);
        }
        if atom(r).is_some_and(|t| t.kind == neutral) {
            return sub(l);
        }
        // An AND is unreachable if any operand is type-only. OR requires
        // every operand to be type-only. Negated guards reverse this logic.
        return match (op, sub(l), sub(r)) {
            (K::And, TypeChecking, _) | (K::And, _, TypeChecking) | (K::Or, TypeChecking, TypeChecking) => TypeChecking,
            (K::Or, NotTypeChecking, _) | (K::Or, _, NotTypeChecking) | (K::And, NotTypeChecking, NotTypeChecking) => NotTypeChecking,
            _ => Other,
        };
    }
    if tokens[0].kind == K::Not {
        return match sub(&tokens[1..]) {
            TypeChecking => NotTypeChecking,
            NotTypeChecking => TypeChecking,
            _ => Other,
        };
    }
    let Some((i, op)) = split else { return Other };
    let (l, mut r) = (&tokens[..i], &tokens[i + 1..]);
    let mut invert = op == K::NotEqual;
    if op == K::Is && r.first().is_some_and(|t| t.kind == K::Not) {
        invert = true;
        r = &r[1..];
    }
    for (name, literal) in [(l, r), (r, l)] {
        if let Some(t) = atom(literal) && matches!(t.kind, K::True | K::False)
            && let Some((n, attr)) = reference(name) && flag(n, attr)
        {
            return if (t.kind == K::True) != invert { TypeChecking } else { NotTypeChecking };
        }
    }
    let (Some(a), Some(b)) = (atom(l), atom(r)) else { return Other };
    let is_name = |t: Token| t.kind == K::Name && t.text(src) == b"__name__";
    let is_main = |t: Token| t.kind == K::String && matches!(t.text(src), b"'__main__'" | b"\"__main__\"");
    if op == K::EqEqual && ((is_name(a) && is_main(b)) || (is_main(a) && is_name(b))) { MainGuard } else { Other }
}
