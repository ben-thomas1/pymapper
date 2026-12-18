//! [`Tee`]: drive two visitors from one parse (e.g. facts + metrics).

use super::events::{
    Assign, Base, Block, BlockKind, BoolOp, BranchKind, Call, DeclKind, Decorator, Def, DefKind, Diagnostic, End,
    Import, LoadSource, Pos, Visitor,
};
use crate::lex::Token;

/// Forwards every event to `.0`, then to `.1`. Static dispatch: events
/// neither visitor uses still compile away.
pub struct Tee<A, B>(pub A, pub B);

impl<A: Visitor, B: Visitor> Visitor for Tee<A, B> {
    #[inline(always)]
    fn token(&mut self, tok: Token) {
        self.0.token(tok);
        self.1.token(tok);
    }
    #[inline(always)]
    fn decorator(&mut self, dec: &Decorator<'_>) {
        self.0.decorator(dec);
        self.1.decorator(dec);
    }
    #[inline(always)]
    fn base(&mut self, base: &Base<'_>) {
        self.0.base(base);
        self.1.base(base);
    }
    #[inline(always)]
    fn def_enter(&mut self, def: &Def<'_>) {
        self.0.def_enter(def);
        self.1.def_enter(def);
    }
    #[inline(always)]
    fn def_exit(&mut self, kind: DefKind, end: End) {
        self.0.def_exit(kind, end);
        self.1.def_exit(kind, end);
    }
    #[inline(always)]
    fn block_enter(&mut self, block: &Block<'_>) {
        self.0.block_enter(block);
        self.1.block_enter(block);
    }
    #[inline(always)]
    fn block_exit(&mut self, kind: BlockKind, end: End, last_case: bool) {
        self.0.block_exit(kind, end, last_case);
        self.1.block_exit(kind, end, last_case);
    }
    #[inline(always)]
    fn exit_stmt(&mut self, keyword: Token) {
        self.0.exit_stmt(keyword);
        self.1.exit_stmt(keyword);
    }
    #[inline(always)]
    fn type_alias(&mut self, name: Token, type_params: &[Token], pos: Pos) {
        self.0.type_alias(name, type_params, pos);
        self.1.type_alias(name, type_params, pos);
    }
    #[inline(always)]
    fn branch(&mut self, kind: BranchKind, tok: Token) {
        self.0.branch(kind, tok);
        self.1.branch(kind, tok);
    }
    #[inline(always)]
    fn ternary(&mut self, tok: Token, extra: u32) {
        self.0.ternary(tok, extra);
        self.1.ternary(tok, extra);
    }
    #[inline(always)]
    fn bool_op(&mut self, op: BoolOp, tok: Token) {
        self.0.bool_op(op, tok);
        self.1.bool_op(op, tok);
    }
    #[inline(always)]
    fn lambda_enter(&mut self, tok: Token) {
        self.0.lambda_enter(tok);
        self.1.lambda_enter(tok);
    }
    #[inline(always)]
    fn lambda_param(&mut self, name: Token) {
        self.0.lambda_param(name);
        self.1.lambda_param(name);
    }
    #[inline(always)]
    fn lambda_body(&mut self) {
        self.0.lambda_body();
        self.1.lambda_body();
    }
    #[inline(always)]
    fn comp_target(&mut self, name: Token, start: u32) {
        self.0.comp_target(name, start);
        self.1.comp_target(name, start);
    }
    #[inline(always)]
    fn comp_end(&mut self, start: u32) {
        self.0.comp_end(start);
        self.1.comp_end(start);
    }
    #[inline(always)]
    fn lambda_exit(&mut self, end: u32) {
        self.0.lambda_exit(end);
        self.1.lambda_exit(end);
    }
    #[inline(always)]
    fn call(&mut self, call: &Call<'_>) {
        self.0.call(call);
        self.1.call(call);
    }
    #[inline(always)]
    fn keyword_arg(&mut self, name: Token) {
        self.0.keyword_arg(name);
        self.1.keyword_arg(name);
    }
    #[inline(always)]
    fn import(&mut self, import: &Import<'_>) {
        self.0.import(import);
        self.1.import(import);
    }
    #[inline(always)]
    fn literal_import(&mut self, module: &[Token], name: Option<Token>, level: u8, pos: Pos, source: LoadSource) {
        self.0.literal_import(module, name, level, pos, source);
        self.1.literal_import(module, name, level, pos, source);
    }
    #[inline(always)]
    fn generated_code(&mut self, head: Token, start: u32, len: u32, fragment: bool, pos: Pos) {
        self.0.generated_code(head, start, len, fragment, pos);
        self.1.generated_code(head, start, len, fragment, pos);
    }
    #[inline(always)]
    fn returned_name(&mut self, name: Token) {
        self.0.returned_name(name);
        self.1.returned_name(name);
    }
    #[inline(always)]
    fn name_guard(&mut self, name: Token, literal: Token) {
        self.0.name_guard(name, literal);
        self.1.name_guard(name, literal);
    }
    #[inline(always)]
    fn assign(&mut self, assign: &Assign<'_>) {
        self.0.assign(assign);
        self.1.assign(assign);
    }
    #[inline(always)]
    fn decl(&mut self, kind: DeclKind, names: &[Token]) {
        self.0.decl(kind, names);
        self.1.decl(kind, names);
    }
    #[inline(always)]
    fn name(&mut self, tok: Token) {
        self.0.name(tok);
        self.1.name(tok);
    }
    #[inline(always)]
    fn target_name(&mut self, tok: Token) {
        self.0.target_name(tok);
        self.1.target_name(tok);
    }
    #[inline(always)]
    fn attribute(&mut self, tok: Token) {
        self.0.attribute(tok);
        self.1.attribute(tok);
    }
    #[inline(always)]
    fn attribute_of(&mut self, tok: Token, base: Option<Token>) {
        self.0.attribute_of(tok, base);
        self.1.attribute_of(tok, base);
    }
    #[inline(always)]
    fn module_member(&mut self, receiver: &[Token], name: Token) {
        self.0.module_member(receiver, name);
        self.1.module_member(receiver, name);
    }
    #[inline(always)]
    fn track_scalars(&self) -> bool {
        self.0.track_scalars() || self.1.track_scalars()
    }
    #[inline(always)]
    fn type_call_visible(&self, head: Token) -> bool {
        self.0.type_call_visible(head) && self.1.type_call_visible(head)
    }
    #[inline(always)]
    fn result_attribute(&mut self, tok: Token, callee: Token) {
        self.0.result_attribute(tok, callee);
        self.1.result_attribute(tok, callee);
    }
    #[inline(always)]
    fn string(&mut self, tok: Token) {
        self.0.string(tok);
        self.1.string(tok);
    }
    #[inline(always)]
    fn string_in(&mut self, tok: Token, role: super::events::StringRole) {
        self.0.string_in(tok, role);
        self.1.string_in(tok, role);
    }
    #[inline(always)]
    fn diagnostic(&mut self, diag: &Diagnostic) {
        self.0.diagnostic(diag);
        self.1.diagnostic(diag);
    }
}
