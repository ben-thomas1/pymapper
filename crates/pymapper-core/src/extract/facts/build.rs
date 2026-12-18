//! The fact-building visitor.

mod dispatch;
mod namespace;
mod plugins;

use super::*;
use crate::extract::events::{
    Assign, Base, Block, BlockKind, Call, Decorator, Def, Diagnostic, End, IfCond, Import, LoadSource, Pos, StringRole, Value, Visitor,
};
use crate::extract::events::DefKind as EvDefKind;
use crate::extract::{Parser, Tee};
use crate::intern::FxHashMap;
use crate::lex::{MAX_SOURCE_LEN, Suppression, Token};

// Block-context flags (inherited by nested blocks and defs).
const B_TC: u8 = 1 << 0;
const B_COND: u8 = 1 << 1;
const B_MAIN: u8 = 1 << 2;
const B_TRY_IE: u8 = 1 << 3;
const B_EXPECT_EXCEPTION: u8 = 1 << 4;

/// Retain one extra row to distinguish an oversized method list.
const MAX_OWN_METHODS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handler {
    Other,
    Import,
    Escapes,
    MayReturn,
}

/// One non-nested arm of an if/else. More than one assignment in an arm
/// leaves its bindings conditional without narrowing any receiver.
#[derive(Default)]
struct Arm {
    first: u32,
    target: Option<Token>,
    returns: bool,
}

#[derive(Clone, Copy, Debug)]
struct Frame {
    kind: BlockKind,
    /// Context flags inside this block.
    flags: u8,
    handler: Handler,
    /// Try body import rows. Each handler saves the range across nested tries.
    imp_start: u32,
    imp_end: u32,
}

/// An open def.
#[derive(Clone, Copy, Debug)]
struct ScopeFrame {
    /// File-relative def row.
    def: u32,
    /// Block depth when the def started: blocks below belong to enclosing scopes.
    blocks: usize,
    /// First typed parameter belonging to this scope.
    typed: usize,
    /// Context flags at the start of the body (only `B_TC` is inherited into a def).
    base: u8,
    /// Context flags of the enclosing code, restored at the end of the def.
    outer: u8,
    /// Filter out names with no lexical bindings in this scope.
    bound: u64,
}

/// Extractor scratch kept in the [`FactStore`] across files (never shrinks).
#[derive(Default, Debug)]
pub(super) struct Scratch {
    /// Def stack; `[0]` is `<module>`.
    scopes: Vec<ScopeFrame>,
    /// Only store an annotation in the facts when its parameter is used as a receiver.
    typed: Vec<(Token, Token)>,
    /// Def flags of each decorator seen since the last def (malformed input can
    /// leave decorators without a def: only the def's own count is used).
    decs: Vec<u16>,
    blocks: Vec<Frame>,
    evidence: EvidenceFilter,
    /// Two-token chains indexed by spelling, with their file-relative names offset.
    pairs: Vec<Option<([Token; 2], u32)>>,
    /// Name hash, scope and source offset. A following call event removes the callee.
    reads: Vec<(u32, Scope, u32)>,
    attributes: Vec<(u32, Scope, Option<Token>, u8)>,
    /// Attribute spelling and scope of a direct self/cls read (zero otherwise).
    member_hashes: Vec<(u32, Scope)>,
    methods: Vec<(u32, Scope)>,
    shadowed_receiver: bool,
    import_names: Vec<(usize, u32, Token)>,
    /// Callees, class bases and function-local definitions whose reads need a lexical scope.
    /// Each value pairs the spelling with its last recorded bare-read scope.
    callees: FxHashMap<u32, (Sym, Scope)>,
    /// Original and local spellings of aliased imports.
    aliases: Vec<[(u32, Sym); 2]>,
    /// Definite lexical bindings. A local read is not evidence for an
    /// unrelated definition or a shadowed import.
    bound: FxHashMap<(Scope, u32), Binding>,
    /// Assignment hints local to a conditional block: depth, scope, name, RHS.
    conditional: Vec<(usize, Scope, u32, Rhs)>,
    /// Candidate computed keys in methods, retained through if/elif/else arms.
    dispatch: Vec<(Scope, u32, Rhs)>,
    /// (lambda depth, name, active in the body). Defaults read the outer scope.
    lambda_params: Vec<(u32, Token, bool)>,
    /// Loop targets take effect after the iterable, for the body only.
    for_names: Vec<(usize, Scope, u32, u32)>,
    scan_apis: Vec<plugins::Api>,
    scan_inputs: Vec<plugins::Saved>,
    scans: Vec<namespace::Scan>,
    /// Comprehension start, target hash, visible in filters.
    comprehensions: Vec<(u32, u32, bool)>,
    exports: Vec<Sym>,
    export_strings: Vec<u32>,
    /// `(statement line, name line)` of imported names not on their statement's first line
    /// (`from x import (\n a,\n b)`), in source order: a `# noqa` on the first line covers
    /// them too.
    split_imports: Vec<(u32, u32)>,
    /// Line of each suppression comment of the current file.
    sup_lines: Vec<u32>,
}

/// Transient source offsets, reusing the space of the two-word binding hints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rhs {
    at: u32,
    /// Template in effect at `key = fmt % value` (zero without a saved template).
    template: u32,
}

/// Limit work per assignment even inside long conditional blocks.
const CAPTURE_HINTS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Binding {
    Visible,
    Local,
    /// The method's first parameter (zero) or the offset of an alias.
    Receiver(u32),
    /// Offset of the value, consulted only by computed attribute lookups.
    Assigned(Rhs),
    /// Receiver copied from a visible name, at this point in source order.
    Alias { at: u32, base: Sym },
    /// Keep the same offset for computed lookups and mark lexical reads on the row.
    Constant { at: u32, row: u32 },
}

/// Slots of the evidence dedup filter (power of two).
const EV_SLOTS: usize = 1024;
const PAIR_SLOTS: usize = 256;

/// Direct-mapped "recently seen" filter in front of the evidence column: most
/// name occurrences repeat (`self`, locals), so this drops nearly all
/// duplicates with one compare; the few that slip through are removed by the
/// sort + dedup at the end of the file. Slots are tagged with a per-file
/// generation, so nothing is cleared between files.
#[derive(Default, Debug)]
struct EvidenceFilter {
    slots: Box<[u64]>,
    generation: u32,
}

impl EvidenceFilter {
    fn begin_file(&mut self) {
        // Scratch moves into and out of the builder each file. Its temporary
        // default must be allocation-free, including for import-only loads.
        if self.slots.is_empty() {
            self.slots = vec![0; EV_SLOTS].into_boxed_slice();
        }
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            // Generation wrapped: stale tags could match again.
            self.slots.fill(0);
            self.generation = 1;
        }
    }

    /// Whether `h` must be recorded (not seen recently in this file).
    #[inline(always)]
    fn fresh(&mut self, h: u32) -> bool {
        let tag = (u64::from(self.generation) << 32) | u64::from(h);
        let slot = &mut self.slots[h as usize & (EV_SLOTS - 1)];
        if *slot == tag {
            return false;
        }
        *slot = tag;
        true
    }
}

/// One cached name chain: first token offset + length -> its run in `names`.
#[derive(Clone, Copy, Default)]
struct ChainKey {
    first: u32,
    len: u32,
    col: ChainCol,
}

/// Shape of the attribute-name argument of a `getattr` / `hasattr` call so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum NameShape {
    /// No token of the argument yet.
    #[default]
    Start,
    /// A plain string literal (content span).
    Const(u32, u32),
    /// An f-string start.
    FStart,
    /// An f-string start then a literal part (span).
    FMid(u32, u32),
    /// A constant prefix (span) followed by something variable.
    Prefix(u32, u32),
    /// Anything else.
    Variable,
}

/// An open `getattr` / `hasattr` call whose attribute-name argument is being classified.
#[derive(Clone, Copy, Debug, Default)]
struct Getattr {
    /// 0 = none, [`GA_GETATTR`] or [`GA_HASATTR`].
    func: u8,
    /// End of the call's `(`: earlier tokens are not arguments.
    after: u32,
    /// Bracket depth inside the call's parentheses.
    depth: u32,
    /// Redundant parentheses around an operand of the lookup.
    groups: u32,
    /// Top-level argument index (0 = object, 1 = name).
    arg: u8,
    /// Receiver when the first argument is a single name or its construction.
    receiver: Option<Token>,
    head: Option<Token>,
    key: Option<Token>,
    seen_object: bool,
    constructed: bool,
    shape: NameShape,
    plus: bool,
    /// The literal on the left of `%` supplies both affixes. Tokens in the
    /// substitution expression must not overwrite its suffix.
    formatting: bool,
    suffix: Option<(u32, u32)>,
    called: bool,
    qualified: bool,
}

const GA_GETATTR: u8 = 1;
const GA_HASATTR: u8 = 2;
/// Most nested `getattr` / `hasattr` calls tracked at once (deeper nesting ends the outermost
/// one conservatively).
const GA_NEST: usize = 4;

struct Builder<'a, S: StrSink, const FULL: bool> {
    src: &'a [u8],
    st: &'a mut FactStore,
    strs: &'a mut S,
    sc: Scratch,
    /// Where this file's rows start.
    base: TableBases,
    file_flags: u8,
    /// Context flags of the innermost block (0 outside blocks).
    cur: u8,
    lambdas: u32,
    /// Base rows pushed since the last `def_enter` (owner not yet known).
    pending_bases: u32,
    /// Last closed `try` at block depth `.0`: its body's import rows.
    last_try: Option<(usize, u32, u32)>,
    /// Keyword offset distinguishes comma lists from statements separated by semicolons.
    last_import: u32,
    /// Scope of a module-level `__getattr__`, if present.
    getattr_scope: Scope,
    getattr_param: Option<Token>,
    getattr_guard: Option<(usize, Sym)>,
    arm: Option<Arm>,
    /// A completed if arm while looking for its optional else.
    then_arm: Option<Arm>,
    /// Offset of the last exception assertion, compared with a with-header.
    last_exception: u32,
    /// Two most recent chains (dedup of repeated chains by token position).
    cache: [ChainKey; 2],
    /// Slot of `cache` to overwrite next.
    cache_next: usize,
    /// Line of the first module-level `__main__` guard (0 = none).
    main_line: u32,
    /// Offset and kind of the most recent name or attribute.
    last_read: (u32, u8),
    /// Only inspect a possible template assignment after seeing a `%` token.
    last_percent: u32,
    /// First attribute and callee in `C(...).field.method()`.
    result: Option<(u32, Token)>,
    /// Callee and returned module of the last literal load.
    loaded: Option<(Token, Token)>,
    /// Open `getattr` / `hasattr` calls, outermost first (`ga_len` of them).
    ga: [Getattr; GA_NEST],
    ga_len: usize,
    /// A dictionary key already recorded with its owning namespace.
    namespace_key: u32,
    /// Quick negative filter for forward references to module constants.
    constants: u64,
}

pub(super) fn extract<S: StrSink, V: Visitor, const FULL: bool>(src: &[u8], st: &mut FactStore, strs: &mut S, extra: V) -> (FileFacts, V) {
    let truncated = src.len() > MAX_SOURCE_LEN;
    let src = if truncated { &src[..MAX_SOURCE_LEN] } else { src };
    strs.begin_file(src);
    let mut sc = std::mem::take(&mut st.scratch);
    sc.scopes.clear();
    sc.typed.clear();
    sc.decs.clear();
    sc.blocks.clear();
    if FULL {
        sc.evidence.begin_file();
        sc.pairs.clear();
        sc.pairs.resize(PAIR_SLOTS, None);
    }
    sc.reads.clear();
    sc.attributes.clear();
    sc.member_hashes.clear();
    sc.methods.clear();
    sc.shadowed_receiver = false;
    sc.import_names.clear();
    sc.callees.clear();
    sc.aliases.clear();
    sc.bound.clear();
    sc.conditional.clear();
    sc.dispatch.clear();
    sc.lambda_params.clear();
    sc.for_names.clear();
    sc.scan_apis.clear();
    sc.scan_inputs.clear();
    sc.scans.clear();
    sc.comprehensions.clear();
    sc.export_strings.clear();
    sc.exports.clear();
    sc.split_imports.clear();
    let base = st.bases();
    let module = st.defs.push(
        DefKind::Module as u8,
        0,
        None,
        NO_PARENT,
        0,
        len32(src.len()),
        1,
        1,
        0,
        0,
        0,
        0,
        0,
        0,
    );
    sc.scopes.push(ScopeFrame { def: module - base.defs, blocks: 0, typed: 0, base: 0, outer: 0, bound: 0 });
    let b = Builder::<S, FULL> {
        src,
        st,
        strs,
        sc,
        base,
        file_flags: if truncated { file_flags::TRUNCATED } else { 0 },
        cur: 0,
        lambdas: 0,
        pending_bases: 0,
        last_try: None,
        last_import: u32::MAX,
        getattr_scope: NO_PARENT,
        getattr_param: None,
        getattr_guard: None,
        arm: None,
        then_arm: None,
        last_exception: 0,
        cache: [ChainKey::default(); 2],
        cache_next: 0,
        main_line: 0,
        last_read: (u32::MAX, 0),
        last_percent: 0,
        result: None,
        loaded: None,
        ga: [Getattr::default(); GA_NEST],
        ga_len: 0,
        namespace_key: u32::MAX,
        constants: 0,
    };
    let mut p = Parser::new(src, Tee(b, extra));
    p.parse_file();
    // The parser's line cursor sits near the end already: this is cheap.
    let end = p.pos(len32(src.len()));
    let lines = if end.col == 0 { end.line - 1 } else { end.line };
    if FULL && let Some(off) = p.lx.second_cell() {
        let second = p.pos(off).line;
        let b = &mut p.v.0;
        let calls = &b.st.calls;
        if (b.base.calls as usize..calls.len() as usize).any(|i| calls.scope[i] == 0 && calls.line[i] > second
            && calls.flags[i] & (call_flags::TYPE_CHECKING | call_flags::LAMBDA) == 0)
        {
            b.st.defs.flags[b.base.defs as usize] |= def_flags::INTERACTIVE;
        }
    }
    // Lines of the suppression comments, from the parser's line index.
    let mut sup_lines = std::mem::take(&mut p.v.0.sc.sup_lines);
    sup_lines.clear();
    for i in 0..p.lx.suppressions().len() {
        let off = p.lx.suppressions()[i].start;
        sup_lines.push(p.pos(off).line);
    }
    let (Tee(mut b, extra), sups) = p.finish();
    let ff = b.finish(&sups, &sup_lines, lines);
    b.sc.sup_lines = sup_lines;
    (ff, extra)
}

impl<S: StrSink, const FULL: bool> Builder<'_, S, FULL> {
    #[inline]
    fn sym(&mut self, t: Token) -> Sym {
        self.strs.ident(self.src, t.start, t.len)
    }

    #[inline]
    fn text(&self, t: Token) -> &[u8] {
        t.text(self.src)
    }

    /// Records a name chain ([`ChainCol`] encoding). Chains longer than
    /// [`MAX_CHAIN`] keep their first `MAX_CHAIN` names.
    fn chain(&mut self, toks: &[Token]) -> ChainCol {
        let toks = &toks[..toks.len().min(MAX_CHAIN)];
        let Some(first) = toks.first() else { return ChainCol::EMPTY };
        let len = toks.len() as u32;
        for k in &self.cache {
            if k.first == first.start && k.len == len {
                return k.col;
            }
        }
        let col = if len == 1 {
            ChainCol { c: self.sym(*first), len: 1 }
        } else if FULL && let &[a, b] = toks {
            // Repeated calls such as self.check() share their two names. Compare
            // source bytes before interning so span and normalised sinks agree.
            let (lhs, rhs) = (self.text(a), self.text(b));
            let key = ((lhs.len() << 4) ^ rhs.len() ^ usize::from(rhs.first().copied().unwrap_or(0))) & (PAIR_SLOTS - 1);
            let start = match self.sc.pairs[key] {
                Some(([prev, attr], start)) if self.text(prev) == lhs && self.text(attr) == rhs => start,
                _ => {
                    let start = len32(self.st.names.len()) - self.base.names;
                    let pair = [self.sym(a), self.sym(b)];
                    self.st.names.extend_from_slice(&pair);
                    self.sc.pairs[key] = Some(([a, b], start));
                    start
                }
            };
            ChainCol { c: Sym::from_index(start), len: 2 }
        } else {
            let start = len32(self.st.names.len()) - self.base.names;
            for &t in toks {
                let s = self.sym(t);
                self.st.names.push(s);
            }
            ChainCol { c: Sym::from_index(start), len: len as u8 }
        };
        self.cache[self.cache_next] = ChainKey { first: first.start, len, col };
        self.cache_next ^= 1;
        col
    }

    /// Keep the ordinary evidence hash for every name. Only mixed uses will
    /// need their enclosing scope in the index.
    #[inline(always)]
    fn evidence(&mut self, h: u32) {
        if self.sc.evidence.fresh(h) {
            self.st.evidence.push(h);
        }
    }

    /// Current scope (file-relative def row).
    #[inline]
    fn scope(&self) -> Scope {
        // Never empty: `<module>` is pushed first and never popped.
        self.sc.scopes.last().map_or(0, |s| s.def)
    }

    #[inline]
    fn def_kind(&self, d: Scope) -> DefKind {
        DefKind::from_u8(self.st.defs.kind[(self.base.defs + d) as usize])
    }

    fn binding(&self, hash: u32) -> Binding {
        if self.sc.for_names.iter().rev().any(|&(at, s, h, _)| h == hash && s == self.scope() && self.sc.blocks.len() > at)
            || self.sc.comprehensions.iter().rev().any(|&(_, h, active)| h == hash && active)
        {
            return Binding::Local;
        }
        let bit = 1u64 << (hash & 63);
        for frame in self.sc.scopes.iter().rev() {
            if frame.bound & bit == 0 || (frame.def != self.scope() && self.def_kind(frame.def) == DefKind::Class) {
                continue;
            }
            if let Some(&local) = self.sc.bound.get(&(frame.def, hash)) {
                return local;
            }
        }
        Binding::Visible
    }

    fn bind(&mut self, hash: u32, binding: Binding) {
        if binding != Binding::Visible || self.binding(hash) != Binding::Visible {
            let frame = self.sc.scopes.last_mut().expect("module scope");
            if binding == Binding::Visible {
                self.sc.for_names.retain(|&(_, s, h, _)| s != frame.def || h != hash);
            }
            frame.bound |= 1u64 << (hash & 63);
            self.sc.bound.insert((frame.def, hash), binding);
        }
    }

    fn lambda_local(&self, tok: Token) -> bool {
        self.lambdas != 0 && self.sc.lambda_params.iter().rev().any(|&(_, n, active)| active && self.text(n) == self.text(tok))
    }

    /// Records a `# noqa` on `line` if it covers F401 (bare, or listing it in any case): on
    /// that line, and on the name lines of a multi-line import statement starting there.
    fn noqa(&mut self, src: &[u8], s: &Suppression, line: u32) {
        if !s.all && !s.codes(src).any(|c| c.eq_ignore_ascii_case(b"F401")) {
            return;
        }
        let none = Run { start: 0, len: 0 };
        self.st.suppressions.push(line, none, sup_kind::NOQA_F401);
        let split = &self.sc.split_imports;
        let first = split.partition_point(|&(stmt, _)| stmt < line);
        let mut prev = line;
        for &(stmt, name) in &split[first..] {
            if stmt != line {
                break;
            }
            // Several names on one continuation line: record the line once.
            if name != prev {
                self.st.suppressions.push(name, none, sup_kind::NOQA_F401);
                prev = name;
            }
        }
    }

    /// Only narrow a spelling when two unrelated classes declare a method
    /// and every occurrence is owned by one of them in a single caller.
    fn own_methods(&mut self, start: usize) {
        let sc = &mut self.sc;
        if sc.shadowed_receiver || !(2..=MAX_OWN_METHODS).contains(&sc.methods.len()) || self.st.bases.len() != self.base.bases {
            return;
        }
        let defs = &self.st.defs;
        let row = |d: Scope| (self.base.defs + d) as usize;
        let owner = |d| defs.parent[row(d)];
        sc.methods.sort_unstable();
        for group in sc.methods.chunk_by(|a, b| a.0 == b.0).filter(|g| g.len() == 2).take(8) {
            let (h, a) = group[0];
            let b = group[1].1;
            if owner(a) == owner(b) || [a, b].iter().any(|&d| defs.decorators_len[row(owner(d))] != 0)
                || self.st.evidence[start..].contains(&h)
            {
                continue;
            }
            let mut uses = sc.member_hashes.iter().filter(|&&(name, _)| name == h);
            let Some(&(_, caller)) = uses.next() else { continue };
            if caller != 0 && [owner(a), owner(b)].contains(&owner(caller)) && uses.all(|&(_, s)| s == caller)
                && let Some(name) = defs.name[row(a)]
            {
                self.st.decls.push(caller, DECL_OWN_METHOD, name);
            }
        }
    }

    fn finish_evidence(&mut self) {
        let src = self.src;
        // A call can use a qualified name while a read uses an import alias,
        // or vice versa. Expand called spellings before checking the reads.
        for &[(h, n), (a, _)] in self.sc.aliases.iter().rev() {
            if self.sc.callees.contains_key(&a) {
                self.sc.callees.insert(h, (n, NO_PARENT));
            }
        }
        for &[(h, _), (a, alias)] in &self.sc.aliases {
            if self.sc.callees.contains_key(&h) {
                self.sc.callees.insert(a, (alias, NO_PARENT));
            }
        }
        for &(h, scope, _) in &self.sc.reads {
            if scope == NO_PARENT {
                continue;
            }
            if self.constants & (1 << (h & 63)) != 0
                && let Some(&Binding::Constant { row, .. }) = self.sc.bound.get(&(0, h))
            {
                self.st.bindings.read_constant(row);
                continue;
            }
            if self.sc.evidence.fresh(h) {
                self.st.evidence.push(h);
            }
            if let Some((name, last)) = self.sc.callees.get_mut(&h)
                && *last != scope
            {
                self.st.decls.push(scope, DECL_VALUE, *name);
                *last = scope;
            }
        }
        for &(h, scope, base, kind) in &self.sc.attributes {
            if let Some(&(name, _)) = self.sc.callees.get(&h) {
                if let Some(t) = base {
                    let receiver = self.strs.ident(src, t.start, t.len);
                    self.st.decls.push(scope, kind, receiver);
                }
                self.st.decls.push(scope, DECL_ATTRIBUTE, name);
            }
        }
        let start = self.base.evidence as usize;
        if !self.sc.import_names.is_empty() {
            sort_dedup_tail(&mut self.st.evidence, start);
            let bare = &self.st.evidence[start..];
            for &(row, name, _) in &self.sc.import_names {
                if bare.binary_search(&name).is_ok() {
                    self.st.imports.flags[row] |= import_flags::NAME_USE;
                }
            }
        }
        self.own_methods(start);
        for &(h, _) in &self.sc.member_hashes {
            if self.sc.evidence.fresh(h) {
                self.st.evidence.push(h);
            }
        }
        sort_dedup_tail(&mut self.st.evidence, start);
    }

    fn finish_arm(&mut self, kind: BlockKind) {
        let prev = self.then_arm.take();
        let Some(mut arm) = self.arm.take() else { return };
        let b = &mut self.st.bindings;
        let rows = &mut self.st.branches;
        let end = self.st.calls.len() - self.base.calls;
        if b.len() != arm.first + 1 {
            arm.target = None;
        }
        if let Some(prev) = prev {
            if prev.returns {
                if arm.target.is_some() {
                    b.flags[arm.first as usize] |= binding_flags::REPLACES_PRIOR;
                }
            } else if let Some(a) = prev.target {
                // Calls in the else arm never see the if assignment, even
                // while evaluating an assignment to the same name.
                *rows.resume.last_mut().expect("if assignment") = end;
                if arm.returns || arm.target.is_some_and(|z| identifier(a.text(self.src)) == identifier(z.text(self.src))) {
                    b.flags[prev.first as usize] |= binding_flags::REPLACES_PRIOR;
                }
            }
        }
        if arm.target.is_some() {
            rows.push(arm.first - self.base.bindings, end, if arm.returns { u32::MAX } else { end });
        }
        if kind == BlockKind::If {
            self.then_arm = Some(arm);
        }
    }

    /// Finalises the file: suppressions, line count, `__all__`, evidence, header.
    /// `sup_lines[i]` is the line of `sups[i]`.
    fn finish(&mut self, sups: &[Suppression], sup_lines: &[u32], lines: u32) -> FileFacts {
        // Decorators / bases never followed by their def (malformed input) are dropped.
        self.claim_header_rows(0, 0);
        let src = self.src;
        let (generated, noqa) = crate::lex::file_directives(src);
        if generated != 0 && self.file_flags & file_flags::MAIN_GUARD == 0 {
            self.st.suppressions.push(generated, Run::EMPTY, sup_kind::GENERATED);
        }
        if noqa != 0 {
            self.st.suppressions.push(noqa, Run::EMPTY, sup_kind::FILE_NOQA_F401);
        }
        for (s, &line) in sups.iter().zip(sup_lines) {
            if s.noqa {
                self.noqa(src, s, line);
                continue;
            }
            let start = len32(self.st.names.len()) - self.base.names;
            for code in s.codes(src) {
                // `code` is a subslice of `src`: recover its offset.
                let off = code.as_ptr() as usize - src.as_ptr() as usize;
                let sym = self.strs.sym(src, off as u32, code.len() as u32);
                self.st.names.push(sym);
            }
            let len = len32(self.st.names.len()) - self.base.names - start;
            let kind = if s.all { sup_kind::ALL } else { sup_kind::CODES };
            self.st.suppressions.push(line, Run { start, len }, kind);
        }
        let m = self.base.defs as usize;
        self.st.defs.end_line[m] = lines.max(1);
        // Diagnostics at end of input sit on the final (zero-width) NEWLINE, which is on the
        // line after the last one when the source ends with a line end: move them to the end
        // of the last line so every fact points into the file.
        let last = lines.max(1);
        for i in self.base.diags as usize..self.st.diags.len() as usize {
            if self.st.diags.line[i] > last {
                self.st.diags.line[i] = last;
                self.st.diags.col[i] = last_line_len(src);
            }
        }
        self.st.exports.extend_from_slice(&self.sc.exports);
        if FULL {
            self.finish_evidence();
        }
        let now = self.st.bases();
        let b = self.base;
        let run = |a: u32, z: u32| Run { start: a, len: z - a };
        let ff = FileFacts {
            defs: run(b.defs, now.defs),
            decorators: run(b.decorators, now.decorators),
            bases: run(b.bases, now.bases),
            params: run(b.params, now.params),
            imports: run(b.imports, now.imports),
            calls: run(b.calls, now.calls),
            bindings: run(b.bindings, now.bindings),
            branches: run(b.branches, now.branches),
            decls: run(b.decls, now.decls),
            names: run(b.names, now.names),
            exports: run(b.exports, now.exports),
            evidence: run(b.evidence, now.evidence),
            diags: run(b.diags, now.diags),
            suppressions: run(b.suppressions, now.suppressions),
            lines,
            flags: self.file_flags,
            doc_lines: 0,
            main_line: self.main_line,
        };
        self.st.scratch = std::mem::take(&mut self.sc);
        ff
    }
}

impl<S: StrSink, const FULL: bool> Visitor for Builder<'_, S, FULL> {
    fn decorator(&mut self, dec: &Decorator<'_>) {
        let chain = self.chain(dec.names);
        let mut flags = if dec.called { dec_flags::CALLED } else { 0 };
        let def = match dec.names.last() {
            _ if dec.overload => def_flags::OVERLOAD,
            Some(&last) => decorator_flags(self.text(last), dec.names.len()),
            None => {
                flags |= dec_flags::COMPLEX;
                def_flags::OTHER_DECORATOR
            }
        };
        self.sc.decs.push(def);
        // The owner is set when the def is entered (`claim_header_rows`).
        self.st.decorators.push(0, chain.c, chain.len, flags);
    }

    fn base(&mut self, b: &Base<'_>) {
        let chain = self.chain(b.names);
        // The subclass already links to this base. Do not also attribute its
        // header token to the enclosing function as a separate value read.
        if FULL && b.keyword.is_none() && !b.starred {
            match b.names {
                [t] => {
                    if let Ok(i) = self.sc.reads.binary_search_by_key(&t.start, |r| r.2) {
                        let (hash, _, _) = self.sc.reads.remove(i);
                        self.evidence(hash);
                        self.sc.callees.insert(hash, (chain.c, NO_PARENT));
                    }
                }
                [base, _] => {
                    // A subscript may have added reads after the base.
                    let attrs = &mut self.sc.attributes;
                    let start = attrs.len().saturating_sub(64);
                    if let Some(i) = attrs[start..].iter().rposition(|a| a.2 == Some(*base)) {
                        let (hash, ..) = attrs.remove(start + i);
                        let name = self.st.names[self.base.names as usize + chain.c.index() + 1];
                        self.sc.callees.insert(hash, (name, NO_PARENT));
                    }
                }
                _ => {}
            }
        }
        let keyword = b.keyword.map(|k| self.sym(k));
        let flags = if b.subscripted { base_flags::SUBSCRIPTED } else { 0 }
            | if b.starred { base_flags::STARRED } else { 0 }
            | if b.protocol { base_flags::PROTOCOL } else { 0 };
        self.st.bases.push(0, chain.c, chain.len, keyword, flags);
        self.pending_bases += 1;
    }

    fn def_enter(&mut self, def: &Def<'_>) {
        use def_flags::*;
        if FULL || self.scope() == 0 {
            self.bind(identifier_hash(def.name.text(self.src)), Binding::Visible);
        }
        if FULL && (!self.sc.scan_apis.is_empty() || plugins::builtin(self.text(def.name))) {
            self.scan_binding(def.name, None, None);
        }
        self.arm = None;
        self.then_arm = None;
        let parent = self.scope();
        let mut flags = 0;
        let n = self.sc.decs.len();
        for &f in &self.sc.decs[n - (def.decorators as usize).min(n)..] {
            flags |= f;
        }
        let kind = match def.kind {
            EvDefKind::Function => DefKind::Function,
            EvDefKind::Class => DefKind::Class,
        };
        if def.is_async {
            flags |= ASYNC;
        }
        if def.has_return_annotation {
            flags |= RETURN_ANNOTATION;
        }
        let name = self.text(def.name);
        if name.len() > 4 && name.starts_with(b"__") && name.ends_with(b"__") {
            flags |= DUNDER;
        } else if name.first() == Some(&b'_') {
            flags |= PRIVATE;
        }
        match self.def_kind(parent) {
            DefKind::Class => flags |= METHOD,
            DefKind::Function => flags |= NESTED,
            DefKind::Module => {}
        }
        if self.cur & B_TC != 0 {
            flags |= TYPE_CHECKING;
        }
        if self.cur & B_COND != 0 {
            flags |= CONDITIONAL;
        }
        if kind == DefKind::Class && self.cur & B_EXPECT_EXCEPTION != 0 {
            flags |= EXPECTED_EXCEPTION;
        }
        let (ndec, nbase) = self.claim_header_rows(def.decorators, def.bases);
        let pstart = self.st.params.len() - self.base.params;
        let scope = self.st.defs.len() - self.base.defs;
        let mut bound = 0;
        let typed = self.sc.typed.len();
        for p in def.params {
            if FULL {
                let h = identifier_hash(p.name.text(self.src));
                bound |= 1u64 << (h & 63);
                let binding = if flags & (METHOD | STATICMETHOD) == METHOD
                    && self.st.params.len() == self.base.params + pstart
                    && matches!(p.name.text(self.src), b"self" | b"cls")
                {
                    Binding::Receiver(0)
                } else {
                    Binding::Local
                };
                self.sc.bound.insert((scope, h), binding);
            }
            let s = self.sym(p.name);
            let mut f = param_kind_u8(p.kind);
            if p.has_default {
                f |= param_flags::DEFAULT;
            }
            if p.annotated {
                f |= param_flags::ANNOTATED;
                if FULL && let Some(mut t) = p.annotation && t.len <= 256 && self.sc.typed.len() - typed < 32 {
                    if t.kind == crate::lex::TokenKind::String {
                        (t.start, t.len) = string_content(self.src, t).unwrap_or((0, 0));
                    }
                    if t.len != 0 {
                        self.sc.typed.push((p.name, t));
                    }
                }
            }
            self.st.params.push(s, f);
        }
        let nparams = (self.st.params.len() - self.base.params - pstart).min(u16::MAX as u32);
        let name = self.sym(def.name);
        if FULL && self.sc.methods.len() <= MAX_OWN_METHODS && kind == DefKind::Function
            && flags & (METHOD | DUNDER | OVERLOAD | TYPE_CHECKING) == METHOD
        {
            self.sc.methods.push((identifier_hash(self.text(def.name)), scope));
        }
        if FULL && flags & NESTED != 0 {
            // A local definition cannot be reached by an unrelated spelling
            // in another scope, even when both definitions share a file.
            self.sc.callees.insert(identifier_hash(self.text(def.name)), (name, NO_PARENT));
        }
        let row = self.st.defs.push(
            kind as u8,
            flags,
            Some(name),
            parent,
            def.start,
            def.start,
            def.start_line,
            def.start_line,
            def.name_pos.line,
            def.name_pos.col,
            ndec,
            nbase,
            pstart,
            nparams as u16,
        );
        let base = self.cur & B_TC;
        if FULL && parent == 0 && self.text(def.name) == b"__getattr__" {
            self.getattr_scope = row - self.base.defs;
            self.getattr_param = def.params.first().map(|p| p.name);
        }
        self.sc.scopes.push(ScopeFrame { def: row - self.base.defs, blocks: self.sc.blocks.len(), typed, base, outer: self.cur, bound });
        self.cur = base;
    }

    fn def_exit(&mut self, _kind: EvDefKind, end: End) {
        self.then_arm = None;
        if self.sc.scopes.len() > 1
            && let Some(s) = self.sc.scopes.pop()
        {
            while FULL && self.sc.scan_apis.last().is_some_and(|a| a.scope == s.def) {
                self.sc.scan_apis.pop();
            }
            let row = (self.base.defs + s.def) as usize;
            self.st.defs.end[row] = end.end;
            self.st.defs.end_line[row] = end.line;
            self.sc.typed.truncate(s.typed);
            while self.sc.dispatch.last().is_some_and(|&(scope, _, _)| scope == s.def) {
                self.sc.dispatch.pop();
            }
            self.cur = s.outer;
        }
    }

    fn block_enter(&mut self, b: &Block<'_>) {
        let depth = self.sc.blocks.len();
        let mut flags = self.cur;
        let mut imp_start = 0;
        let mut imp_end = 0;
        let mut handler = Handler::Other;
        if FULL {
            if b.kind != BlockKind::IfElse {
                self.then_arm = None;
            }
            self.arm = match b.kind {
                BlockKind::If | BlockKind::IfElse if flags & B_COND == 0 && b.cond == IfCond::Other =>
                    Some(Arm { first: self.st.bindings.len(), ..Arm::default() }),
                _ => None,
            };
        }
        match b.kind {
            BlockKind::If | BlockKind::Elif | BlockKind::IfElse => {
                flags |= B_COND;
                match b.cond {
                    IfCond::TypeChecking => flags |= B_TC,
                    IfCond::MainGuard if self.scope() == 0 && b.kind == BlockKind::If && flags & B_TC == 0 => {
                        flags |= B_MAIN;
                        if self.file_flags & file_flags::MAIN_GUARD == 0 {
                            self.main_line = b.pos.line;
                        }
                        self.file_flags |= file_flags::MAIN_GUARD;
                    }
                    _ => {}
                }
            }
            BlockKind::Try => {
                flags |= B_COND;
                imp_start = self.st.imports.len();
            }
            BlockKind::Except => {
                flags |= B_COND;
                if let Some((d, s, e)) = self.last_try && d == depth {
                    (imp_start, imp_end) = (s, e);
                }
                if b.catches_import {
                    flags |= B_TRY_IE;
                    handler = Handler::Import;
                }
            }
            BlockKind::For
            | BlockKind::While
            | BlockKind::LoopElse
            | BlockKind::TryElse
            | BlockKind::Finally
            | BlockKind::Case => flags |= B_COND,
            BlockKind::With if self.last_exception > b.keyword.start => flags |= B_EXPECT_EXCEPTION,
            BlockKind::With | BlockKind::Match => {}
        }
        self.sc.blocks.push(Frame { kind: b.kind, flags, handler, imp_start, imp_end });
        self.cur = flags;
    }

    fn exit_stmt(&mut self, keyword: Token) {
        use crate::lex::TokenKind as K;
        if FULL && keyword.kind == K::Return && let Some(arm) = &mut self.arm {
            arm.returns = true;
        }
        if self.cur & B_TRY_IE == 0 {
            return;
        }
        // A conditional raise does not make the failure inevitable. A
        // possible earlier return can also bypass a later direct raise.
        if keyword.kind == K::Raise {
            if let Some(f) = self.sc.blocks.last_mut() && f.handler == Handler::Import {
                f.handler = Handler::Escapes;
            }
        } else {
            let start = self.sc.scopes.last().map_or(0, |s| s.blocks);
            for f in self.sc.blocks[start..].iter_mut().rev() {
                if keyword.kind != K::Return && matches!(f.kind, BlockKind::For | BlockKind::While) {
                    break;
                }
                if f.handler == Handler::Import {
                    f.handler = Handler::MayReturn;
                }
            }
        }
    }

    fn block_exit(&mut self, kind: BlockKind, _end: End, _last_case: bool) {
        if let Some(f) = self.sc.blocks.pop() {
            if f.kind == BlockKind::Try {
                self.last_try = Some((self.sc.blocks.len(), f.imp_start, self.st.imports.len()));
            } else if f.kind == BlockKind::Except {
                self.last_try = Some((self.sc.blocks.len(), f.imp_start, f.imp_end));
                if f.handler != Handler::Other {
                    // A deliberate availability probe uses the import even if
                    // the failure propagates and the dependency is required.
                    let flag = if f.handler == Handler::Escapes { import_flags::NAME_USE } else { import_flags::TRY_IMPORT_ERROR };
                    for row in f.imp_start as usize..f.imp_end as usize {
                        let mut scope = self.st.imports.scope[row];
                        while scope != self.scope() && self.def_kind(scope) == DefKind::Class {
                            scope = self.st.defs.parent[(self.base.defs + scope) as usize];
                        }
                        if scope == self.scope() {
                            self.st.imports.flags[row] |= flag;
                        }
                    }
                }
            }
        }
        while self.sc.conditional.last().is_some_and(|v| v.0 > self.sc.blocks.len()) {
            self.sc.conditional.pop();
        }
        if self.getattr_guard.is_some_and(|(depth, _)| depth == self.sc.blocks.len()) {
            self.getattr_guard = None;
        }
        if kind == BlockKind::For {
            if FULL {
                self.finish_scan();
            }
            while self.sc.for_names.last().is_some_and(|p| p.0 == self.sc.blocks.len()) {
                self.sc.for_names.pop();
            }
        }
        if FULL && matches!(kind, BlockKind::If | BlockKind::IfElse) {
            self.finish_arm(kind);
        }
        // Blocks below the current def's start belong to enclosing scopes.
        self.cur = match (self.sc.scopes.last(), self.sc.blocks.last()) {
            (Some(s), Some(f)) if self.sc.blocks.len() > s.blocks => f.flags,
            (Some(s), _) => s.base,
            (None, f) => f.map_or(0, |f| f.flags),
        };
    }

    fn lambda_enter(&mut self, _tok: Token) {
        self.lambdas += 1;
    }

    fn lambda_param(&mut self, tok: Token) {
        self.sc.lambda_params.push((self.lambdas, tok, false));
    }

    fn lambda_body(&mut self) {
        for (depth, _, active) in self.sc.lambda_params.iter_mut().rev() {
            if *depth != self.lambdas {
                break;
            }
            *active = true;
        }
    }

    fn lambda_exit(&mut self, _end: u32) {
        while self.sc.lambda_params.last().is_some_and(|p| p.0 == self.lambdas) {
            self.sc.lambda_params.pop();
        }
        self.lambdas = self.lambdas.saturating_sub(1);
    }

    fn comp_target(&mut self, name: Token, start: u32) {
        if !FULL { return; }
        self.sc.shadowed_receiver |= matches!(self.text(name), b"self" | b"cls");
        // Later clauses must not retroactively mask reads in earlier iterables.
        if let Some((head, _, active)) = self.sc.comprehensions.last_mut() && *head == start {
            *active = true;
            return;
        }
        let h = identifier_hash(name.text(self.src));
        // The result expression precedes the binding that explains its names.
        for (hash, scope, at) in self.sc.reads.iter_mut().rev() {
            if *at < start {
                break;
            }
            if *hash == h {
                *scope = NO_PARENT;
            }
        }
        self.sc.comprehensions.push((start, h, false));
    }

    fn branch(&mut self, kind: crate::extract::events::BranchKind, _: Token) {
        if !FULL { return; }
        if kind == crate::extract::events::BranchKind::CompIf && let Some(last) = self.sc.comprehensions.last_mut() {
            last.2 = true;
        }
    }

    fn comp_end(&mut self, start: u32) {
        if !FULL { return; }
        while self.sc.comprehensions.last().is_some_and(|p| p.0 == start) {
            self.sc.comprehensions.pop();
        }
    }

    fn call(&mut self, c: &Call<'_>) {
        if c.receiver == Receiver::None && let [name] = c.names && matches!(self.text(*name), b"globals" | b"exec") {
            self.file_flags |= file_flags::DYNAMIC_BINDINGS;
        }
        if self.scope() == 0 && c.names.len() == 2 && self.text(c.names[0]) == b"__all__" {
            self.file_flags |= file_flags::ALL_DYNAMIC;
        }
        if !FULL { return; }
        // An over-long chain keeps its last names (the callee), with an unknown receiver.
        let (names, recv) = match c.names.len() > MAX_CHAIN {
            true => (&c.names[c.names.len() - MAX_CHAIN..], Receiver::Unknown),
            false => (c.names, c.receiver),
        };
        // A variable named self or cls can also hold an ordinary local.
        // Respect assignments in source order, including rebinding in a method.
        let recv = if matches!(recv, Receiver::SelfAttr | Receiver::ClsAttr)
            && let Some(&head) = names.first()
            && !matches!(self.binding(identifier_hash(self.text(head))), Binding::Receiver(0) | Binding::Visible)
        {
            Receiver::Dotted
        } else {
            recv
        };
        let mut flags = receiver_u8(recv) << call_flags::RECEIVER_SHIFT;
        let hint = match (recv, names) {
            (Receiver::Unknown, [head, ..]) if names.len() < MAX_CHAIN => {
                self.result.filter(|(first, _)| *first == head.start).map(|(_, callee)| {
                    if let Some((load, module)) = self.loaded && load.start == callee.start {
                        flags = call_flags::LOADED_MODULE;
                        module
                    } else {
                        callee
                    }
                })
            }
            (Receiver::Dotted, [param, _]) if self.lambdas == 0 && !self.sc.typed.is_empty() => {
                let start = self.sc.scopes.last().map_or(0, |s| s.typed);
                self.sc.typed[start..].iter().find(|(name, _)| self.text(*name) == self.text(*param)).map(|&(_, t)| t)
            }
            _ => None,
        };
        let chain = if let Some(callee) = hint {
            let start = len32(self.st.names.len()) - self.base.names;
            for token in std::iter::once(callee).chain(names.iter().copied()) {
                let sym = self.sym(token);
                self.st.names.push(sym);
            }
            flags |= call_flags::RECEIVER_HINT;
            ChainCol { c: Sym::from_index(start), len: names.len() as u8 + 1 }
        } else {
            self.chain(names)
        };
        if let Some(tok) = names.last() {
            let h = if tok.start != self.last_read.0 {
                identifier_hash(tok.text(self.src))
            } else if self.last_read.1 == DECL_VALUE {
                let h = self.sc.reads.pop().expect("last name").0;
                self.evidence(h);
                h
            } else {
                self.sc.attributes.pop().expect("last attribute").0
            };
            self.last_read.0 = u32::MAX;
            let name = if chain.len == 1 {
                chain.c
            } else {
                self.st.names[self.base.names as usize + chain.c.index() + chain.len as usize - 1]
            };
            self.sc.callees.insert(h, (name, NO_PARENT));
        }
        let scope = self.scope();
        if self.cur & B_MAIN != 0 {
            flags |= call_flags::MAIN_GUARD;
        }
        if self.cur & B_TC != 0 {
            flags |= call_flags::TYPE_CHECKING;
        }
        if self.lambdas > 0 {
            flags |= call_flags::LAMBDA;
            if let [tok] = names && recv == Receiver::None && self.lambda_local(*tok) {
                flags |= call_flags::LAMBDA_PARAMETER;
            }
        }
        if let [base, name] = c.names
            && matches!((self.text(*base), self.text(*name)), (b"self", b"assertRaises" | b"assertRaisesRegex") | (b"pytest", b"raises"))
        {
            self.last_exception = c.lpar.start;
        }
        self.st.calls.push(scope, chain.c, chain.len, flags, c.pos.line, c.pos.col);
        if let [base, method] = c.names && scope != 0
            && matches!((self.text(*base), self.text(*method)), (b"inspect", b"currentframe") | (b"sys", b"_getframe"))
        {
            self.caller_lookup(c.lpar);
        }
        if !self.sc.for_names.is_empty() && (!self.sc.scan_apis.is_empty() || !self.sc.scan_inputs.is_empty()) {
            self.plugin_load(c);
        }
        if !self.sc.scans.is_empty() {
            self.scan_call(c);
        }
        if c.receiver == Receiver::None && c.names.len() == 1 {
            let func = match self.text(c.names[0]) {
                b"getattr" => GA_GETATTR,
                b"hasattr" => GA_HASATTR,
                b"globals" | b"locals" | b"vars" => {
                    self.namespace(c.names[0], c.lpar);
                    0
                }
                _ => 0,
            };
            if func == 0 && scope != 0 && self.lambdas == 0 && self.cur & B_TC == 0 {
                let arg = self.src[c.lpar.end() as usize..].trim_ascii_start();
                if self.sc.scopes.iter().rev().nth(1).is_some_and(|p| self.def_kind(p.def) == DefKind::Class)
                    && let Some(rest) = self.forwarded_receiver(arg)
                {
                    self.st.decls.push(scope, DECL_PASS_RECEIVER, chain.c);
                    self.receiver_prefix(rest, scope);
                    if !self.sc.dispatch.is_empty() {
                        self.forward_key(c);
                    }
                }
            }
            if func != 0 {
                if self.ga_len == GA_NEST {
                    let outer = self.ga[0];
                    self.ga.copy_within(1.., 0);
                    self.ga_len -= 1;
                    self.getattr_end(outer);
                }
                self.ga[self.ga_len] = Getattr { func, after: c.lpar.start + c.lpar.len, ..Getattr::default() };
                self.ga_len += 1;
            }
        } else if !self.sc.dispatch.is_empty() && c.names.len() == 2 && self.lambdas == 0 && self.cur & B_TC == 0
            && matches!(c.receiver, Receiver::SelfAttr | Receiver::ClsAttr | Receiver::Dotted)
        {
            self.forward_key(c);
        }
    }

    fn import(&mut self, i: &Import<'_>) {
        if (FULL || self.scope() == 0) && !i.star && let Some(t) = i.alias.or(i.name).or_else(|| i.module.first().copied()) {
            let h = identifier_hash(t.text(self.src));
            self.bind(h, Binding::Visible);
            self.sc.import_names.push((self.st.imports.len() as usize, h, t));
            if FULL {
                self.scan_import(i, t);
            }
        }
        let module = self.chain(i.module);
        let name = i.name.map(|t| self.sym(t));
        let alias = i.alias.map(|t| self.sym(t));
        if FULL && let (Some(n), Some(a), Some(nt), Some(at)) = (name, alias, i.name, i.alias) {
            self.sc.aliases.push([(identifier_hash(nt.text(self.src)), n), (identifier_hash(at.text(self.src)), a)]);
        }
        let mut flags = 0;
        if i.keyword.start == self.last_import {
            flags |= import_flags::CONTINUATION;
        }
        self.last_import = i.keyword.start;
        if i.from {
            flags |= import_flags::FROM;
        }
        if i.star {
            flags |= import_flags::STAR;
        }
        if i.lazy {
            flags |= import_flags::LAZY;
        }
        if self.cur & B_TC != 0 {
            flags |= import_flags::TYPE_CHECKING;
        }
        if self.cur & B_TRY_IE != 0 {
            flags |= import_flags::TRY_IMPORT_ERROR;
        }
        if self.cur & B_COND != 0 {
            flags |= import_flags::CONDITIONAL;
        }
        let level = i.level.min(255) as u8;
        let scope = self.scope();
        let dline = (i.pos.line - i.module_pos.line).min(255) as u8;
        self.st.imports.push(scope, module.c, module.len, name, alias, level, flags, i.pos.line, i.pos.col, dline, i.module_pos.col);
        if i.stmt_line != i.pos.line {
            self.sc.split_imports.push((i.stmt_line, i.pos.line));
        }
    }

    fn literal_import(&mut self, module: &[Token], name: Option<Token>, level: u8, pos: Pos, source: LoadSource) {
        let mut flags = import_flags::NAME_USE;
        let generated = match source {
            LoadSource::Literal { head, result } => {
                if self.lambda_local(head) {
                    return;
                }
                self.loaded = result.map(|m| (head, m));
                false
            }
            LoadSource::Generated { continuation } => {
                if continuation {
                    flags |= import_flags::CONTINUATION;
                }
                true
            }
        };
        let chain = self.chain(module);
        let name = name.map(|t| self.sym(t));
        if name.is_some() {
            flags |= import_flags::FROM;
        }
        if self.cur & B_TC != 0 {
            flags |= import_flags::TYPE_CHECKING;
        }
        if self.cur & B_TRY_IE != 0 {
            flags |= import_flags::TRY_IMPORT_ERROR;
        }
        if generated || self.cur & B_COND != 0 {
            flags |= import_flags::CONDITIONAL;
        }
        self.st.imports.push(self.scope(), chain.c, chain.len, name, None, level, flags, pos.line, pos.col, u8::from(generated), u32::MAX);
    }

    fn generated_code(&mut self, head: Token, start: u32, len: u32, fragment: bool, pos: Pos) {
        if !self.lambda_local(head) {
            crate::extract::loads::embedded(self.src, start, len, fragment, pos, self);
        }
    }

    fn name_guard(&mut self, name: Token, literal: Token) {
        if self.scope() == self.getattr_scope && self.getattr_guard.is_none()
            && self.getattr_param.is_some_and(|param| self.text(param) == self.text(name))
            && let Some((s, len)) = string_content(self.src, literal) && len != 0 && len <= 256
        {
            self.getattr_guard = Some((self.sc.blocks.len(), self.strs.ident(self.src, s, len)));
        }
    }

    fn returned_name(&mut self, name: Token) {
        if self.scope() == self.getattr_scope {
            if let Some((_, attr)) = self.getattr_guard {
                self.st.decls.push(self.getattr_scope, DECL_LAZY_GUARD, attr);
            } else if self.cur & B_COND != 0 {
                return;
            }
            let sym = self.sym(name);
            self.st.decls.push(self.getattr_scope, DECL_LAZY_RETURN, sym);
        }
    }

    fn assign(&mut self, a: &Assign<'_>) {
        // Import resolution consults module bindings, including re-exports.
        if !FULL && self.scope() != 0 { return; }
        if FULL && let [name] = a.target && matches!(name.text(self.src), b"self" | b"cls") {
            self.sc.shadowed_receiver = true;
        }
        // Value first: it usually repeats the chain of the call event just seen.
        // An unpacked target gets one element of the value: its shape is unknown.
        let (value, value_chain) = match a.value {
            _ if FULL && a.scalar && self.scope() == 0 && self.sc.blocks.is_empty()
                && constant_name(self.text(a.target[0])) =>
                (ValueKind::Constant, ChainCol { c: Sym::from_index(a.pos.col), len: 0 }),
            Value::None => (ValueKind::None, ChainCol::EMPTY),
            _ if a.unpacked => (ValueKind::Other, ChainCol::EMPTY),
            Value::Call { names } => match self.loaded {
                Some((head, module)) if names.first().copied() == Some(head) =>
                    (ValueKind::LoadedModule, self.chain(&[module])),
                _ => (ValueKind::Call, self.chain(names)),
            },
            Value::Name(names) => (ValueKind::Name, self.chain(names)),
            Value::Strings(_) => (ValueKind::Strings, ChainCol::EMPTY),
            Value::Other => (ValueKind::Other, ChainCol::EMPTY),
        };
        let target = self.chain(a.target);
        let mut flags = (value as u8) << binding_flags::VALUE_SHIFT;
        if a.unpacked {
            flags |= binding_flags::UNPACKED;
        }
        if a.starred {
            flags |= binding_flags::STARRED;
        }
        if self.cur & B_TC != 0 {
            flags |= binding_flags::TYPE_CHECKING;
        }
        if self.cur & B_COND != 0 {
            flags |= binding_flags::CONDITIONAL;
        }
        if self.cur & B_MAIN != 0 && self.sc.blocks.len() == 1 {
            flags |= binding_flags::REPLACES_PRIOR;
        }
        let scope = self.scope();
        if scope == 0 && a.target.len() == 1 && self.text(a.target[0]) == b"__all__" {
            self.dunder_all(a);
        }
        if a.kind == crate::extract::events::AssignKind::ForTarget && let [t] = a.target {
            self.sc.for_names.push((self.sc.blocks.len(), scope, identifier_hash(t.text(self.src)), a.op.start));
        }
        if let [name] = a.target
            && matches!(a.kind, crate::extract::events::AssignKind::Plain | crate::extract::events::AssignKind::Annotated)
            && self.cur & B_TC == 0
            && !matches!(a.value, Value::None)
        {
            let h = identifier_hash(name.text(self.src));
            if FULL && matches!(value, ValueKind::Call | ValueKind::Name) && let Some(arm) = &mut self.arm {
                arm.target = Some(*name);
            }
            let at = a.op.end();
            let mut rhs = Rhs { at, template: 0 };
            if FULL && !self.sc.scan_apis.is_empty() && !a.unpacked && matches!(a.value, Value::Call { .. } | Value::Other)
                && self.sc.scan_inputs.len() < CAPTURE_HINTS
                && let Some(input) = self.saved_scan(at)
            {
                self.sc.scan_inputs.push(input);
            }
            if FULL && !a.unpacked && self.last_percent > at && self.last_percent - at <= MAX_EVIDENCE_STR as u32 {
                // A second % can be arithmetic inside the substitution.
                let left = &self.src[at as usize..self.last_percent as usize];
                let mut name = left.split(|&b| b == b'%').next().unwrap_or_default().trim_ascii();
                while let Some(inner) = name.strip_prefix(b"(") {
                    name = inner.trim_ascii_start();
                }
                while let Some(inner) = name.strip_suffix(b")") {
                    name = inner.trim_ascii_end();
                }
                if !name.is_empty() && name.iter().copied().all(is_ident_byte)
                    && let Some(fmt) = self.assigned(identifier_hash(name), CAPTURE_HINTS)
                {
                    rhs.template = fmt.at;
                }
            }
            if FULL && scope != 0 {
                if !self.sc.dispatch.is_empty() {
                    self.sc.dispatch.retain(|&(s, key, _)| s != scope || key != h);
                }
                if !a.unpacked && matches!(a.value, Value::Other)
                    && self.sc.dispatch.len() < CAPTURE_HINTS
                    && self.sc.scopes.iter().rev().nth(1).is_some_and(|p| self.def_kind(p.def) == DefKind::Class)
                    && (rhs.template != 0 || self.may_format(at as usize))
                {
                    self.sc.dispatch.push((scope, h, rhs));
                }
            }
            if self.cur & B_COND != 0 {
                if FULL {
                    if !a.unpacked && let Value::Name([v]) = a.value
                        && let Some(source) = self.assigned(identifier_hash(self.text(*v)), CAPTURE_HINTS)
                    {
                        rhs = source;
                    }
                    self.sc.conditional.push((self.sc.blocks.len(), scope, h, rhs));
                }
            } else {
                if value == ValueKind::Constant {
                    self.constants |= 1 << (h & 63);
                    self.bind(h, Binding::Constant { at, row: self.st.bindings.len() });
                } else if FULL && !a.unpacked && let Value::Name([v]) = a.value {
                    // An unpacked element is distinct from its container.
                    let source = identifier_hash(v.text(self.src));
                    let binding = match self.binding(source) {
                        Binding::Visible => Binding::Alias { at, base: value_chain.c },
                        Binding::Alias { base, .. } => Binding::Alias { at, base },
                        Binding::Assigned(source) => Binding::Assigned(source),
                        Binding::Receiver(_) => Binding::Receiver(at),
                        _ => Binding::Assigned(rhs),
                    };
                    self.bind(h, binding);
                    self.sc.aliases.push([(source, value_chain.c), (h, target.c)]);
                } else {
                    self.bind(h, Binding::Assigned(rhs));
                }
            }
        }
        let calls = &self.st.calls.line[self.base.calls as usize..];
        let prior = calls.iter().rev().take(31).take_while(|&&n| n >= a.pos.line).count() as u8;
        self.st.bindings.push(
            scope,
            target.c,
            target.len,
            assign_kind_u8(a.kind) | (prior << 3),
            flags,
            value_chain.c,
            value_chain.len,
            a.pos.line,
        );
    }

    fn decl(&mut self, kind: crate::extract::events::DeclKind, names: &[Token]) {
        if !FULL { return; }
        let scope = self.scope();
        for &t in names {
            if kind == crate::extract::events::DeclKind::Global {
                self.bind(identifier_hash(t.text(self.src)), Binding::Visible);
            }
            let s = self.sym(t);
            self.st.decls.push(scope, decl_kind_u8(kind), s);
        }
    }

    #[inline]
    fn name(&mut self, tok: Token) {
        if !FULL { return; }
        let h = identifier_hash(self.text(tok));
        if self.lambda_local(tok) {
            return;
        }
        match self.binding(h) {
            Binding::Constant { .. } => {
                // A later comprehension target can still shadow this read.
                self.sc.reads.push((h, self.scope(), tok.start));
                return;
            }
            Binding::Visible => {}
            _ => return,
        }
        self.last_read = (tok.start, DECL_VALUE);
        self.sc.reads.push((h, self.scope(), tok.start));
    }

    fn target_name(&mut self, _: Token) {}

    #[inline]
    fn attribute_of(&mut self, tok: Token, base: Option<Token>) {
        if !FULL { return; }
        if tok.len == 8 && self.text(tok) == b"__dict__" && let Some(owner) = base {
            self.namespace(owner, tok);
        }
        let h = identifier_hash(self.text(tok));
        let caller = base.map_or(0, |t| self.member_caller(t));
        self.sc.member_hashes.push((h, caller));
        self.last_read = (tok.start, DECL_ATTRIBUTE);
        self.sc.attributes.push((h, self.scope(), base, DECL_RECEIVER));
    }

    #[inline(always)]
    fn track_scalars(&self) -> bool { FULL }

    #[inline(always)]
    fn type_call_visible(&self, head: Token) -> bool { FULL && !self.lambda_local(head) }

    #[inline]
    fn module_member(&mut self, receiver: &[Token], tok: Token) {
        if !FULL || receiver.is_empty() || receiver.len() > 8 || !constant_name(self.text(tok)) {
            return;
        }
        let head = receiver[0];
        if self.lambda_local(head) {
            return;
        }
        // Resolve the receiver at the read. The final namespace also contains
        // earlier imports shadowed by a subsequent assignment.
        let base = match self.binding(identifier_hash(self.text(head))) {
            Binding::Visible => self.sym(head),
            Binding::Alias { base, .. } => base,
            _ => return,
        };
        let scope = self.scope();
        self.st.decls.push(scope, DECL_CONSTANT_RECEIVER, base);
        for &t in &receiver[1..] {
            let part = self.sym(t);
            self.st.decls.push(scope, DECL_CONSTANT_RECEIVER, part);
        }
        let name = self.sym(tok);
        self.st.decls.push(scope, DECL_CONSTANT_ATTRIBUTE, name);
    }

    #[inline]
    fn result_attribute(&mut self, tok: Token, callee: Token) {
        if !FULL { return; }
        self.attribute_of(tok, Some(callee));
        self.sc.member_hashes.last_mut().expect("attribute").1 = 0;
        self.sc.attributes.last_mut().expect("attribute").3 = DECL_RESULT_RECEIVER;
        self.result = Some((tok.start, callee));
    }

    fn string_in(&mut self, tok: Token, role: StringRole) {
        if !FULL { return; }
        if role == StringRole::Literal || tok.start == self.namespace_key {
            return;
        }
        let Some((s, l)) = string_content(self.src, tok) else { return };
        let src = self.src;
        let scope = self.scope();
        let text = &src[s as usize..(s + l) as usize];
        // Retain a returned label as weak name evidence without crediting
        // the import of an unrelated object with the same spelling.
        if role == StringRole::Returned && !text.is_empty() && text.len() <= MAX_EVIDENCE_STR
            && text.iter().copied().all(is_ident_byte) && !text[0].is_ascii_digit()
        {
            self.sc.member_hashes.push((evidence_hash(text), 0));
            return;
        }
        // A literal read from an imported receiver has an owner. Recording
        // it as free text would also grant every unrelated module a hit.
        if self.ga_len > 0 {
            let i = self.ga_len - 1;
            let ga = self.ga[i];
            if ga.arg == 1 && ga.depth == 0 && ga.shape == NameShape::Start
                && let Some(receiver) = ga.receiver
                && matches!(src[(tok.start + tok.len) as usize..].trim_ascii_start().first(), Some(b',' | b')'))
                && !text.is_empty() && text.iter().all(|&b| is_ident_byte(b))
            {
                if !ga.constructed && self.member_caller(receiver) != 0 {
                    self.sc.member_hashes.push((identifier_hash(text), scope));
                    return;
                }
                if self.binding(identifier_hash(receiver.text(src))) == Binding::Visible
                    && self.sc.import_names.iter().any(|&(row, _, t)| self.st.imports.scope[row] == 0 && t.text(src) == receiver.text(src))
                {
                    let owner = self.sym(receiver);
                    let name = self.strs.sym(src, s, l);
                    self.st.decls.push(scope, DECL_RECEIVER, owner);
                    self.st.decls.push(scope, DECL_ATTRIBUTE, name);
                    self.ga[i].qualified = true;
                    return;
                }
            }
        }
        let (ev, out) = (&mut self.sc.evidence, &mut self.st.evidence);
        if role == StringRole::Code && text.len() <= 4096 {
            // Lex a short literal without evaluating it or following imports.
            let mut lx = crate::lex::Lexer::new(text);
            loop {
                let t = lx.next_token();
                match t.kind {
                    crate::lex::TokenKind::EndOfFile => break,
                    crate::lex::TokenKind::Name => self.sc.reads.push((identifier_hash(t.text(text)), scope, s + t.start)),
                    _ => {}
                }
            }
            return;
        }
        if role == StringRole::Export {
            self.sc.export_strings.push(evidence_hash(text));
            return;
        }
        let mut push = |h: u32| {
            if ev.fresh(h) {
                out.push(h);
            }
        };
        // A quoted annotation can name a class also called by a dead function.
        // Preserve its scope and simple receiver just like an unquoted type.
        if role == StringRole::Annotation {
            annotation_names(src, tok, |name, receiver| {
                let h = identifier_hash(name.text(src));
                push(h);
                if receiver.is_some() {
                    self.sc.attributes.push((h, scope, receiver, DECL_RECEIVER));
                } else {
                    self.sc.reads.push((h, scope, name.start));
                }
            });
        }
        match classify_string(text) {
            StrShape::Path if role != StringRole::Annotation || !text.contains(&b':') => path_pushes(text, &mut push),
            StrShape::TypeExpr if role != StringRole::Annotation => type_expr_idents(text, |seg| push(identifier_hash(seg))),
            _ => {}
        }
    }

    #[inline(always)]
    fn token(&mut self, tok: Token) {
        if !FULL { return; }
        if tok.kind == crate::lex::TokenKind::Percent {
            self.last_percent = tok.start;
        }
        if self.ga_len > 0 {
            self.getattr_token(tok);
        }
    }

    fn diagnostic(&mut self, d: &Diagnostic) {
        self.st.diags.push(diag_kind_u8(d.kind), d.pos.line, d.pos.col);
    }
}

impl<S: StrSink, const FULL: bool> Builder<'_, S, FULL> {
    fn member_caller(&self, t: Token) -> Scope {
        let name = self.text(t);
        if self.lambdas == 0 && matches!(name, b"self" | b"cls") && self.binding(identifier_hash(name)) == Binding::Receiver(0) {
            self.scope()
        } else {
            0
        }
    }

    /// Feeds a token to the open `getattr` / `hasattr` calls (see [`NameShape`]), innermost
    /// first, and ends those it closes.
    fn getattr_token(&mut self, t: Token) {
        use crate::lex::TokenKind as K;
        let mut i = self.ga_len;
        while i > 0 {
            i -= 1;
            let ga = self.ga[i];
            if t.start < ga.after {
                continue;
            }
            if t.kind == K::Name && ga.arg == 1 && ga.depth == 0 && ga.shape == NameShape::Start
                && matches!(self.src[t.end() as usize..].trim_ascii_start().first(), Some(b',' | b')'))
            {
                self.ga[i].key = Some(t);
            }
            if t.kind == K::Name && ga.arg == 1 && ga.depth == 0
                && (ga.shape == NameShape::Start || ga.plus)
                && let Some((shape, suffix)) = self.saved_pattern(t)
            {
                if ga.shape == NameShape::Start {
                    self.ga[i].shape = shape;
                    self.ga[i].suffix = suffix;
                } else if let NameShape::Const(s, l) = shape {
                    self.ga[i].suffix = Some((s, l));
                }
                self.ga[i].plus = false;
                continue;
            }
            if step_getattr(&mut self.ga[i], self.src, t) {
                let mut done = self.ga[i];
                done.called = t.kind == K::RPar && self.src[(t.start + t.len) as usize..].trim_ascii_start().starts_with(b"(");
                self.ga.copy_within(i + 1..self.ga_len, i);
                self.ga_len -= 1;
                self.getattr_end(done);
            }
        }
    }

    /// Start of the last simple assignment visible from this lookup.
    /// Only direct lookup sites consult all active conditional hints.
    fn assigned(&self, hash: u32, max_hints: usize) -> Option<Rhs> {
        self.sc.conditional.iter().rev().take(max_hints)
            .find(|&&(_, scope, h, _)| scope == self.scope() && h == hash)
            .map(|&(_, _, _, rhs)| rhs)
            .or_else(|| match self.binding(hash) {
                Binding::Assigned(rhs) => Some(rhs),
                Binding::Receiver(at) if at != 0 => Some(Rhs { at, template: 0 }),
                Binding::Constant { at, .. } | Binding::Alias { at, .. } => Some(Rhs { at, template: 0 }),
                _ => None,
            })
    }

    fn assigned_value(&self, t: Token) -> Option<&[u8]> {
        let at = self.assigned(identifier_hash(t.text(self.src)), usize::MAX)?.at;
        Some(self.src[at as usize..].trim_ascii_start())
    }

    /// Reuse the ordinary lookup classifier for saved prefixes and suffixes.
    fn saved_pattern(&self, t: Token) -> Option<(NameShape, Option<(u32, u32)>)> {
        let saved = self.assigned(identifier_hash(t.text(self.src)), usize::MAX)?;
        self.rhs_pattern(saved)
    }

    fn rhs_pattern(&self, saved: Rhs) -> Option<(NameShape, Option<(u32, u32)>)> {
        use crate::lex::TokenKind as K;
        let rhs = self.src[saved.at as usize..].trim_ascii_start();
        let offset = (self.src.len() - rhs.len()) as u32;
        let mut lx = crate::lex::Lexer::new(rhs);
        let mut ga = Getattr { arg: 1, ..Getattr::default() };
        for _ in 0..24 {
            let mut tok = lx.next_token();
            if matches!(tok.kind, K::Newline | K::EndOfFile | K::Semi) {
                return (matches!(ga.shape, NameShape::Const(..) | NameShape::Prefix(..)) || ga.suffix.is_some())
                    .then_some((ga.shape, ga.suffix));
            }
            tok.start += offset;
            if saved.template != 0 && tok.kind == K::Name && ga.shape == NameShape::Start {
                let template = self.src[saved.template as usize..].trim_ascii_start();
                let mut value = crate::lex::Lexer::new(template);
                let mut literal = value.next_token();
                while literal.kind == K::LPar && value.bracket_depth() <= 8 {
                    literal = value.next_token();
                }
                if literal.kind == K::String
                    && (0..value.bracket_depth()).all(|_| value.next_token().kind == K::RPar)
                    && matches!(value.next_token().kind, K::Newline | K::Semi | K::EndOfFile)
                {
                    tok = literal;
                    tok.start += (self.src.len() - template.len()) as u32;
                }
            }
            if step_getattr(&mut ga, self.src, tok) {
                break;
            }
        }
        None
    }

    /// Use the last simple assignment before the lookup. Otherwise the
    /// resolver can associate a reassigned alias with its first receiver.
    fn receiver_alias(&self, t: Token) -> Option<Token> {
        use crate::lex::TokenKind as K;
        let rhs = self.assigned_value(t)?;
        if !rhs.first().copied().is_some_and(is_ident_byte) {
            return None;
        }
        let mut lx = crate::lex::Lexer::new(rhs);
        let mut alias = lx.next_token();
        let mut end = lx.next_token().kind;
        if end == K::LPar {
            for _ in 0..24 {
                match lx.next_token().kind {
                    K::RPar if lx.bracket_depth() == 0 => {
                        end = lx.next_token().kind;
                        break;
                    }
                    K::EndOfFile => return None,
                    _ => {}
                }
            }
        }
        if alias.kind != K::Name || !matches!(end, K::Newline | K::Semi | K::EndOfFile) {
            return None;
        }
        alias.start += (self.src.len() - rhs.len()) as u32;
        Some(alias)
    }

    /// Record the receiver together with the known parts of the attribute.
    /// Constant names are ordinary attribute reads.
    fn getattr_end(&mut self, ga: Getattr) {
        let shape = if ga.arg == 0 { NameShape::Variable } else { ga.shape };
        if let NameShape::Const(s, l) = shape {
            if l > 0 && (l as usize) <= MAX_EVIDENCE_STR {
                if !ga.qualified {
                    let name = &self.src[s as usize..(s + l) as usize];
                    self.sc.attributes.push((evidence_hash(name), self.scope(), ga.receiver, DECL_RECEIVER));
                }
                if let Some(base) = ga.receiver && !ga.constructed {
                    self.module_member(&[base], Token { start: s, len: l, kind: crate::lex::TokenKind::Name });
                }
            }
            return;
        }
        let prefix = match shape {
            NameShape::Prefix(s, l) if l > 0 => Some((s, l)),
            _ => None,
        };
        if prefix.is_none() && ga.suffix.is_none() {
            if ga.func != GA_GETATTR {
                return;
            }
            self.file_flags |= file_flags::DYNAMIC_GETATTR;
        }
        let Some(target) = ga.head else { return };
        let receiver = ga.receiver.and_then(|t| self.receiver_alias(t)).unwrap_or(target);
        let owner = self.sym(receiver);
        let scope = self.scope();
        let kind = if ga.receiver.is_none() { DECL_LOOKUP_CHAIN } else if ga.called { DECL_LOOKUP_CALL } else { DECL_LOOKUP };
        self.st.decls.push(scope, kind, owner);
        self.lookup_affixes(scope, prefix, ga.suffix);
        if scope != 0 && prefix.is_none() && ga.suffix.is_none() && let Some(key) = ga.key {
            self.lookup_key(scope, key);
        }
    }

    fn lookup_affixes(&mut self, scope: Scope, prefix: Option<(u32, u32)>, suffix: Option<(u32, u32)>) {
        for (kind, span) in [(DECL_GETATTR_PREFIX, prefix), (DECL_GETATTR_SUFFIX, suffix)] {
            if let Some((s, l)) = span {
                let sym = self.strs.sym(self.src, s, l);
                self.st.decls.push(scope, kind, sym);
            }
        }
    }

    /// At `def_enter`: gives the def about to be pushed the last `decorators` / `bases` rows
    /// pushed since the previous def (at most `u8::MAX` each: the rows nearest the def) and
    /// drops the others (left by malformed input), so each table stays grouped by def in row
    /// order. Returns the kept counts.
    fn claim_header_rows(&mut self, decorators: u32, bases: u32) -> (u8, u8) {
        let owner = self.st.defs.len() - self.base.defs;
        let pending = len32(self.sc.decs.len());
        self.sc.decs.clear();
        let ndec = decorators.min(pending).min(u8::MAX as u32);
        let t = &mut self.st.decorators;
        if let Some(r) = claim(&mut t.owner, pending, ndec, owner) {
            t.drain_rows(r);
        }
        let pending = std::mem::take(&mut self.pending_bases);
        let nbase = bases.min(pending).min(u8::MAX as u32);
        let t = &mut self.st.bases;
        if let Some(r) = claim(&mut t.owner, pending, nbase, owner) {
            t.drain_rows(r);
        }
        (ndec as u8, nbase as u8)
    }

    /// Module-level `__all__` binding.
    fn dunder_all(&mut self, a: &Assign<'_>) {
        use crate::extract::events::AssignKind as K;
        self.file_flags |= file_flags::ALL_DEFINED;
        let append = match a.kind {
            K::Plain | K::Annotated => false,
            K::Augmented if self.text(a.op) == b"+=" => true,
            _ => {
                self.file_flags |= file_flags::ALL_DYNAMIC;
                return;
            }
        };
        if !append && !matches!(a.value, Value::None) && self.cur & B_COND == 0 {
            self.sc.exports.clear();
            self.file_flags &= !(file_flags::ALL_DYNAMIC | file_flags::ALL_PUBLIC);
        }
        match a.value {
            Value::Strings(strs) => {
                for &t in strs {
                    match string_content(self.src, t) {
                        Some((s, l)) => {
                            let sym = self.strs.sym(self.src, s, l);
                            self.sc.exports.push(sym);
                        }
                        None => self.file_flags |= file_flags::ALL_DYNAMIC,
                    }
                }
            }
            // `__all__: list[str]` binds nothing.
            Value::None => {}
            Value::Other if exports_public(&self.src[(a.op.start + a.op.len) as usize..]) => {
                // Names introduced later cannot be in this snapshot.
                self.file_flags |= file_flags::ALL_DYNAMIC | file_flags::ALL_PUBLIC;
                for &(row, h, t) in &self.sc.import_names {
                    if self.st.imports.scope[row] == 0 && self.binding(h) == Binding::Visible && !t.text(self.src).starts_with(b"_") {
                        self.sc.exports.push(self.strs.ident(self.src, t.start, t.len));
                    }
                }
                for row in self.base.defs as usize + 1..self.st.defs.len() as usize {
                    if self.st.defs.parent[row] == 0 && self.st.defs.flags[row] & (def_flags::PRIVATE | def_flags::DUNDER) == 0
                        && let Some(name) = self.st.defs.name[row]
                    {
                        self.sc.exports.push(name);
                    }
                }
            }
            _ => self.file_flags |= file_flags::ALL_DYNAMIC,
        }
        // Keep names from explicit fragments such as ['plugin'] + EXTRA.
        // For static lists the exports themselves already record these names.
        if self.file_flags & file_flags::ALL_DYNAMIC != 0 {
            self.st.evidence.extend_from_slice(&self.sc.export_strings);
        }
        self.sc.export_strings.clear();
    }
}

/// Recognise the bounded `[s for s in dir() if not s.startswith('_')]` idiom.
/// The full expression must match, including the same loop variable at each use.
fn exports_public(src: &[u8]) -> bool {
    use crate::lex::{Lexer, TokenKind as K};
    let src = src.trim_ascii_start();
    if !src.starts_with(b"[") {
        return false;
    }
    let mut lx = Lexer::new(src);
    let mut next = || lx.next_token();
    next();
    let item = next();
    let name = item.text(src);
    item.kind == K::Name && next().kind == K::For && next().text(src) == name
        && next().kind == K::In && matches!(next().text(src), b"dir" | b"globals" | b"locals" | b"vars")
        && next().kind == K::LPar && next().kind == K::RPar
        && next().kind == K::If && next().kind == K::Not && next().text(src) == name
        && next().kind == K::Dot && next().text(src) == b"startswith"
        && next().kind == K::LPar && matches!(next().text(src), b"'_'" | b"\"_\"")
        && next().kind == K::RPar && next().kind == K::RSqb
        && matches!(next().kind, K::EndOfFile | K::Newline | K::Semi)
}

/// Sorts `v[from..]` and removes duplicates from it.
fn sort_dedup_tail(v: &mut Vec<u32>, from: usize) {
    v[from..].sort_unstable();
    let mut w = from;
    for r in from..v.len() {
        if w == from || v[r] != v[w - 1] {
            v[w] = v[r];
            w += 1;
        }
    }
    v.truncate(w);
}

/// Sets the owner of the last `keep` of the `pending` rows at the end of a table's owner
/// column to `def`; returns the other pending rows, to be drained from every column.
fn claim(owner: &mut [Scope], pending: u32, keep: u32, def: Scope) -> Option<std::ops::Range<usize>> {
    let len = owner.len();
    owner[len - keep as usize..].fill(def);
    (pending > keep).then(|| len - pending as usize..len - keep as usize)
}

/// Byte length of the last line of `src`, without its line end.
fn last_line_len(src: &[u8]) -> u32 {
    let mut end = src.len();
    if end > 0 && src[end - 1] == b'\n' {
        end -= 1;
    }
    if end > 0 && src[end - 1] == b'\r' {
        end -= 1;
    }
    let start = src[..end].iter().rposition(|&b| b == b'\n' || b == b'\r').map_or(0, |i| i + 1);
    len32(end - start)
}

/// Content span `(start, len)` of a plain string literal token (prefix and quotes stripped).
pub(in crate::extract) fn string_content(src: &[u8], t: Token) -> Option<(u32, u32)> {
    let s = t.text(src);
    let mut i = 0;
    while i < s.len() && s[i].is_ascii_alphabetic() {
        i += 1;
    }
    let q = *s.get(i)?;
    if q != b'"' && q != b'\'' {
        return None;
    }
    let ql = if s.len() >= i + 6 && s[i + 1] == q && s[i + 2] == q { 3 } else { 1 };
    let start = i + ql;
    let end = s.len().checked_sub(ql)?;
    if end < start || !s[end..].iter().all(|&b| b == q) {
        return None;
    }
    Some((t.start + start as u32, (end - start) as u32))
}

/// Identifier byte (non-ASCII bytes allowed, as in the lexer).
#[inline]
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Exact offsets for the same bounded annotation shapes used in check and impact.
pub(crate) fn annotation_names(src: &[u8], t: Token, mut visit: impl FnMut(Token, Option<Token>)) {
    let Some((s, l)) = string_content(src, t) else { return };
    let text = &src[s as usize..(s + l) as usize];
    if classify_string(text) == StrShape::Other || text.contains(&b':') {
        return;
    }
    // A string inside a quoted hint can be Literal/Annotated metadata,
    // including through an alias. Keep it only in familiar type containers.
    let mut depth = 0;
    let mut types = [false; 16];
    let mut skip = [false; MAX_EVIDENCE_STR];
    let mut i = 0;
    while i < text.len() {
        match text[i] {
            b'[' => {
                if depth == types.len() { return; }
                let owner = text[..i].rsplit(|&b| !is_ident_byte(b)).next().unwrap_or_default();
                types[depth] = matches!(owner, b"list" | b"List" | b"dict" | b"Dict" | b"set" | b"Set"
                    | b"tuple" | b"Tuple" | b"Optional" | b"Union" | b"Unpack");
                depth += 1;
            }
            b']' if depth == 0 => return,
            b']' => depth -= 1,
            q @ (b'\'' | b'"') => {
                let start = i + 1;
                let Some(n) = text[start..].iter().position(|&b| b == q) else { return };
                i = start + n;
                if depth == 0 || !types[depth - 1] || classify_string(&text[start..i]) == StrShape::Other {
                    skip[start..i].fill(true);
                }
            }
            _ => {}
        }
        i += 1;
    }
    if depth != 0 {
        return;
    }
    let mut prev = None;
    for seg in text.split(|&b| !is_ident_byte(b)).filter(|s| !s.is_empty()) {
        let start = (seg.as_ptr() as usize - src.as_ptr() as usize) as u32;
        if skip[(start - s) as usize] {
            continue;
        }
        let name = Token { kind: crate::lex::TokenKind::Name, start, len: len32(seg.len()) };
        let receiver = if start > s && src[start as usize - 1] == b'.' { prev } else { None };
        visit(name, receiver);
        prev = Some(name);
    }
}

/// Longest string literal considered as name evidence.
const MAX_EVIDENCE_STR: usize = 200;

/// Retain the fixed outer parts of a simple percent template without
/// evaluating its arguments. A preceding concatenation may supply the prefix.
fn percent_pattern(ga: &mut Getattr, src: &[u8]) -> bool {
    let (s, len, whole) = match (ga.shape, ga.suffix) {
        (NameShape::Const(s, len), _) => (s, len, true),
        (_, Some((s, len))) => (s, len, false),
        _ => return false,
    };
    if len as usize > MAX_EVIDENCE_STR {
        return false;
    }
    let mut parts = src[s as usize..(s + len) as usize].split(|&c| c == b'%');
    let prefix = parts.next().expect("first part").len() as u32;
    let mut suffix = None;
    for part in parts {
        if part.is_empty() {
            // A literal %% cannot be part of a Python definition's identifier.
            ga.shape = NameShape::Const(0, 0);
            ga.suffix = None;
            return true;
        }
        let Some(tail) = part.strip_prefix(b"s") else { return false };
        suffix = Some(tail.len() as u32);
    }
    let Some(n) = suffix else { return false };
    if whole {
        ga.shape = if prefix > 0 { NameShape::Prefix(s, prefix) } else { NameShape::Variable };
    }
    ga.suffix = (n != 0).then_some((s + len - n, n));
    true
}

/// Advances `ga` by token `t`; returns whether the call ended (its closing bracket, or the
/// comma after the name argument).
fn step_getattr(ga: &mut Getattr, src: &[u8], t: Token) -> bool {
    use crate::lex::TokenKind as K;
    match t.kind {
        K::LPar if ga.depth == 0 && ((ga.arg == 0 && !ga.seen_object)
            || (ga.arg == 1 && (ga.shape == NameShape::Start || ga.plus))) =>
        {
            ga.groups += 1;
            return false;
        }
        K::RPar if ga.depth == 0 && ga.groups != 0 => {
            ga.groups -= 1;
            return false;
        }
        K::RPar | K::RSqb | K::RBrace if ga.depth == 0 => return true,
        K::Comma if ga.depth == 0 && ga.groups == 0 => {
            ga.arg += 1;
            return ga.arg >= 2;
        }
        _ => {}
    }
    if ga.arg == 0 && ga.depth == 0 {
        if t.kind == K::LPar && ga.receiver.is_some() && !ga.constructed {
            // The resolver will check whether this callee is a class.
            ga.constructed = true;
        } else if !ga.seen_object {
            ga.receiver = (t.kind == K::Name).then_some(t);
            ga.head = ga.receiver;
        } else {
            ga.receiver = None;
        }
        ga.seen_object = true;
    }
    if ga.arg == 1 && ga.depth == 0 && t.kind == K::Percent && !ga.formatting {
        ga.formatting = percent_pattern(ga, src);
    }
    if ga.arg == 1 && ga.depth == 0 && (!ga.formatting || (t.kind == K::Plus && ga.shape != NameShape::Const(0, 0))) {
        ga.formatting = false;
        ga.suffix = match t.kind {
            K::String if ga.plus => string_content(src, t),
            K::FStringMiddle | K::TStringMiddle if ga.shape != NameShape::FStart => Some((t.start, t.len)),
            K::FStringEnd | K::TStringEnd => ga.suffix,
            _ => None,
        };
        ga.plus = t.kind == K::Plus;
        ga.shape = match (ga.shape, t.kind) {
            (NameShape::Start, K::String) => match string_content(src, t) {
                Some((s, l)) => NameShape::Const(s, l),
                None => NameShape::Variable,
            },
            (NameShape::Start, K::FStringStart | K::TStringStart) => NameShape::FStart,
            (NameShape::Const(s, l), K::Plus) => NameShape::Prefix(s, l),
            (NameShape::Const(..), K::String) => NameShape::Const(0, 0),
            (NameShape::FStart, K::FStringMiddle | K::TStringMiddle) => NameShape::FMid(t.start, t.len),
            (NameShape::FMid(s, l), K::FStringEnd | K::TStringEnd) => NameShape::Const(s, l),
            (NameShape::FStart, K::FStringEnd | K::TStringEnd) => NameShape::Const(0, 0),
            (NameShape::FMid(s, l), K::LBrace) => NameShape::Prefix(s, l),
            (p @ NameShape::Prefix(..), _) => p,
            _ => NameShape::Variable,
        };
    }
    match t.kind {
        K::LPar | K::LSqb | K::LBrace => ga.depth += 1,
        K::RPar | K::RSqb | K::RBrace => ga.depth -= 1,
        _ => {}
    }
    false
}

/// Most segments of a dotted path whose prefixes get a path hash.
const MAX_PATH_SEGS: usize = 8;

/// What a string literal's content looks like, for name evidence.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StrShape {
    /// An identifier or a dotted path (see [`path_pushes`]).
    Path,
    /// A quoted type expression (see [`type_expr_idents`]).
    TypeExpr,
    Other,
}

// Byte classes of `classify_string`.
const C_IDENT: u8 = 1;
const C_DIGIT: u8 = 2;
/// `.` or `:` (path separators).
const C_SEP: u8 = 4;
/// Allowed in a type expression besides identifier bytes and `.`.
const C_TYPE: u8 = 8;
/// `[` or `|`: a type expression needs one.
const C_TRIGGER: u8 = 16;

static STR_CLASS: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let b = i as u8;
        t[i] = if b.is_ascii_digit() {
            C_IDENT | C_DIGIT
        } else if b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 {
            C_IDENT
        } else {
            match b {
                b'.' | b':' => C_SEP,
                b'[' | b'|' => C_TYPE | C_TRIGGER,
                b']' | b',' | b'\'' | b'"' | b' ' => C_TYPE,
                _ => 0,
            }
        };
        i += 1;
    }
    t
};

/// Classifies `s` in one pass (one table load per byte, stopping at the first byte that
/// rules out both shapes):
/// - [`StrShape::Path`]: identifier bytes and `.` / `:` separators, at most one `:`, every
///   segment non-empty and not starting with a digit (`name`, `pkg.mod.func`, `pkg.mod:attr`);
/// - [`StrShape::TypeExpr`]: only identifier bytes, `.`, `[`, `]`, `,`, `|`, quotes and spaces,
///   with at least one `[` or `|` (`"Dict[str, Foo]"`, `"Foo | None"`); prose never qualifies.
///
/// Empty strings and strings longer than [`MAX_EVIDENCE_STR`] are [`StrShape::Other`].
pub(crate) fn classify_string(s: &[u8]) -> StrShape {
    if s.is_empty() || s.len() > MAX_EVIDENCE_STR {
        return StrShape::Other;
    }
    let (mut path, mut ty, mut trigger) = (true, true, false);
    let mut colons = 0u32;
    // At the start of a path segment (start of string or after a separator).
    let mut seg_start = true;
    for &b in s {
        let c = STR_CLASS[b as usize];
        if c & C_IDENT != 0 {
            path &= !(seg_start && c & C_DIGIT != 0);
            seg_start = false;
        } else if c & C_SEP != 0 {
            path &= !seg_start;
            seg_start = true;
            if b == b':' {
                colons += 1;
                ty = false;
            }
        } else {
            path = false;
            if c & C_TYPE == 0 {
                return StrShape::Other;
            }
            trigger |= c & C_TRIGGER != 0;
        }
        if !path && !ty {
            return StrShape::Other;
        }
    }
    if path && !seg_start && colons <= 1 {
        StrShape::Path
    } else if ty && trigger {
        StrShape::TypeExpr
    } else {
        StrShape::Other
    }
}

/// For a [`StrShape::Path`] string, calls `push` with the evidence hash of each segment and of
/// each prefix of two segments or more with `:` read as `.` (`pkg.mod`, `pkg.mod.attr`):
/// string references to modules and definitions by dotted path.
pub(crate) fn path_pushes(s: &[u8], mut push: impl FnMut(u32)) {
    debug_assert_eq!(classify_string(s), StrShape::Path);
    let mut buf = [0u8; MAX_EVIDENCE_STR];
    let mut segs = 0;
    let mut start = 0;
    for (i, &b) in s.iter().enumerate() {
        let sep = b == b'.' || b == b':';
        buf[i] = if sep { b'.' } else { b };
        if sep {
            push(evidence_hash(&s[start..i]));
            segs += 1;
            if (2..=MAX_PATH_SEGS).contains(&segs) {
                push(evidence_hash(&buf[..i]));
            }
            start = i + 1;
        }
    }
    push(evidence_hash(&s[start..]));
    segs += 1;
    if (2..=MAX_PATH_SEGS).contains(&segs) {
        push(evidence_hash(&buf[..s.len()]));
    }
}

/// For a [`StrShape::TypeExpr`] string, calls `f` with each identifier (segments of
/// identifier bytes not starting with a digit).
fn type_expr_idents(s: &[u8], mut f: impl FnMut(&[u8])) {
    debug_assert_eq!(classify_string(s), StrShape::TypeExpr);
    for seg in s.split(|&b| !is_ident_byte(b)) {
        if !seg.is_empty() && !seg[0].is_ascii_digit() {
            f(seg);
        }
    }
}

/// Def flags from one decorator's last name.
fn decorator_flags(last: &[u8], chain_len: usize) -> u16 {
    use def_flags::*;
    match last {
        b"property" | b"cached_property" => PROPERTY,
        b"setter" | b"getter" | b"deleter" if chain_len >= 2 => PROPERTY,
        b"staticmethod" => STATICMETHOD,
        b"classmethod" => CLASSMETHOD,
        b"abstractmethod" => ABSTRACT,
        b"abstractproperty" => ABSTRACT | PROPERTY,
        b"abstractclassmethod" => ABSTRACT | CLASSMETHOD,
        b"abstractstaticmethod" => ABSTRACT | STATICMETHOD,
        _ => OTHER_DECORATOR,
    }
}
