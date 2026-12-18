//! Sparse bindings for typing guards, decorators, module loaders and builtins. Keep the conventional
//! spellings in standalone fragments until an import or local binding says otherwise.

use crate::lex::{Token, TokenKind as K};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Binding {
    Module,
    Torch,
    TorchJit,
    Flag,
    Overload,
    Print,
    Protocol,
    Literal,
    Annotated,
    TypeArgument,
    ImportLib,
    ImportModule,
    Builtins,
    ImportBuiltin,
    ImportError,
    BroadError,
    Execute,
    Snippet(Token),
    Other,
}

pub(super) fn builtin(name: &[u8]) -> Binding {
    match name {
        b"print" => Binding::Print,
        b"__import__" => Binding::ImportBuiltin,
        b"exec" => Binding::Execute,
        b"ImportError" | b"ModuleNotFoundError" => Binding::ImportError,
        b"Exception" | b"BaseException" => Binding::BroadError,
        _ => Binding::Other,
    }
}

fn member(module: Binding, name: &[u8]) -> Binding {
    match (module, name) {
        (Binding::Module, b"TYPE_CHECKING") => Binding::Flag,
        (Binding::Module, b"overload") => Binding::Overload,
        (Binding::Module, b"Protocol") => Binding::Protocol,
        (Binding::Module, b"Literal") => Binding::Literal,
        (Binding::Module, b"Annotated") => Binding::Annotated,
        (Binding::Module, b"cast" | b"ForwardRef") => Binding::TypeArgument,
        // TorchScript registers signatures before the Python implementation.
        (Binding::Torch, b"jit" | b"_jit_internal") => Binding::TorchJit,
        (Binding::TorchJit, b"_overload" | b"_overload_method") => Binding::Overload,
        _ => Binding::Other,
    }
}

/// Peel parentheses only for exact leaf matches (not to split expressions).
pub(super) fn ungroup(mut tokens: &[Token]) -> &[Token] {
    while let [open, inner @ .., close] = tokens
        && open.kind == K::LPar && close.kind == K::RPar
    {
        tokens = inner;
    }
    tokens
}

pub(super) fn atom(tokens: &[Token]) -> Option<Token> {
    if let [token] = ungroup(tokens) { Some(*token) } else { None }
}

/// A bare name or a single attribute, optionally parenthesised.
pub(super) fn reference(tokens: &[Token]) -> Option<(Token, Option<Token>)> {
    match ungroup(tokens) {
        [n] if n.kind == K::Name => Some((*n, None)),
        [base @ .., dot, n] if dot.kind == K::Dot && n.kind == K::Name => {
            let m = atom(base)?;
            (m.kind == K::Name).then_some((m, Some(*n)))
        }
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Typing<'src> {
    // Class locals apply to that class body, never to its methods or nested classes.
    pub bindings: Vec<(&'src [u8], Binding, u32)>,
    pub class: u32,
}

impl<'src> Typing<'src> {
    #[inline]
    pub fn lookup(&self, name: &[u8]) -> Binding {
        for &(n, binding, class) in self.bindings.iter().rev() {
            if (class == 0 || class == self.class) && n == name {
                return binding;
            }
        }
        match name {
            b"typing" | b"typing_extensions" => Binding::Module,
            b"TYPE_CHECKING" | b"overload" | b"Protocol" | b"Literal" | b"Annotated" | b"cast" | b"ForwardRef" => member(Binding::Module, name),
            _ => builtin(name),
        }
    }

    pub fn dotted(&self, module: &[u8], name: &[u8]) -> Binding {
        member(self.lookup(module), name)
    }

    pub fn reference(&self, src: &[u8], names: &[Token]) -> Binding {
        match names {
            [n] => self.lookup(n.text(src)),
            [m, n] => self.dotted(m.text(src), n.text(src)),
            [m, sub, n] => member(self.dotted(m.text(src), sub.text(src)), n.text(src)),
            _ => Binding::Other,
        }
    }

    #[inline]
    pub fn bind(&mut self, name: &'src [u8], binding: Binding) {
        let binding = if self.bindings.len() >= 64 && matches!(binding, Binding::ImportLib | Binding::ImportModule
            | Binding::ImportBuiltin | Binding::Builtins | Binding::Execute | Binding::Snippet(_)
            | Binding::ImportError | Binding::BroadError)
        {
            Binding::Other
        } else {
            binding
        };
        if self.lookup(name) != binding {
            self.bindings.push((name, binding, self.class));
        }
    }

    pub fn import(&mut self, src: &'src [u8], module: &[Token], level: u32, name: Option<Token>, alias: Option<Token>) {
        let bound = alias.or(name).unwrap_or_else(|| module[0]);
        let binding = match module {
            [m] if level == 0 && matches!(m.text(src), b"typing" | b"typing_extensions") => {
                name.map_or(Binding::Module, |t| member(Binding::Module, t.text(src)))
            }
            [m, tail @ ..] if level == 0 && m.text(src) == b"torch" => {
                let owner = match tail {
                    _ if alias.is_none() && name.is_none() => Binding::Torch,
                    [] => Binding::Torch,
                    [sub] => member(Binding::Torch, sub.text(src)),
                    _ => Binding::Other,
                };
                name.map_or(owner, |t| member(owner, t.text(src)))
            }
            [m] if level == 0 && m.text(src) == b"importlib" => match name.map(|n| n.text(src)) {
                None => Binding::ImportLib,
                Some(b"import_module") => Binding::ImportModule,
                _ => Binding::Other,
            },
            [m] if level == 0 && m.text(src) == b"builtins" => name.map_or(Binding::Builtins, |n| builtin(n.text(src))),
            _ => Binding::Other,
        };
        self.bind(bound.text(src), binding);
    }
}
