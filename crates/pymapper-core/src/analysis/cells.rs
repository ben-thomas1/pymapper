//! Marimo uses ordinary module-level assignments and decorators, available
//! both to the lean metrics pass and to full dead-code analysis.

use crate::extract::facts::{DefKind, NameBinding, ValueKind, def_flags};
use crate::index::{Index, NONE};
use crate::intern::FxHashMap;
use crate::reach::BitSet;
use crate::roots::Origin;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Object { Module, Constructor, App }

/// Return an empty set without allocating when the project has no marimo
/// cells. Repeated cell functions named `_` are independent declarations.
pub(super) fn marimo(ix: &Index) -> BitSet {
    let mut out = BitSet::default();
    let sym = |name: &[u8]| ix.strings().get(name);
    let (Some(module), Some(app), Some(cell)) = (sym(b"marimo"), sym(b"App"), sym(b"cell")) else { return out };
    if ix.module_node(b"marimo", 0).and_then(|m| ix.file(m)).is_some_and(|f| ix.file_origin(f) == Origin::FirstParty) {
        return out;
    }
    let st = ix.facts();
    let mut objects = FxHashMap::default();
    for f in 0..ix.file_count() {
        let ff = ix.file_facts(f);
        if ff.decorators.len == 0 || ix.file_node(f) == NONE || ix.file_origin(f) != Origin::FirstParty {
            continue;
        }
        let view = ix.file_view(f);
        if !ff.imports.range().any(|i| view.import_module(i) == [module]) {
            continue;
        }
        objects.clear();
        let mut bindings = view.runtime_bindings();
        for d in 1..ff.defs.len {
            let row = ff.defs.start as usize + d as usize;
            if st.defs.parent[row] != 0 {
                continue;
            }
            while let Some((scope, name, binding)) = bindings.before(st.defs.start_line[row]) {
                if scope != 0 {
                    continue;
                }
                let object = match binding {
                    NameBinding::Import(i) if st.imports.level[i] == 0 && view.import_module(i) == [module] => {
                        match st.imports.name[i] {
                            Some(s) if s == app => Some(Object::Constructor),
                            None => Some(Object::Module),
                            _ => None,
                        }
                    }
                    NameBinding::Assignment(i) if !st.bindings.retains_prior(i) => {
                        match (st.bindings.value_kind(i), view.binding_value(i)) {
                            (ValueKind::Name, [s]) => objects.get(s).copied(),
                            (ValueKind::Name, [s, ctor]) if *ctor == app && objects.get(s) == Some(&Object::Module) => Some(Object::Constructor),
                            (ValueKind::Call, [s]) if objects.get(s) == Some(&Object::Constructor) => Some(Object::App),
                            (ValueKind::Call, [s, ctor]) if *ctor == app && objects.get(s) == Some(&Object::Module) => Some(Object::App),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(object) = object {
                    objects.insert(name, object);
                } else {
                    objects.remove(&name);
                }
            }
            if st.defs.kind[row] == DefKind::Function as u8 && st.defs.flags[row] & def_flags::TYPE_CHECKING == 0
                && view.decorators(d).any(|i| matches!(view.decorator_chain(i), [s, c] if *c == cell && objects.get(s) == Some(&Object::App)))
            {
                if out.is_empty() {
                    out = BitSet::new(ix.node_count());
                }
                out.insert(ix.def_node(f, d));
            }
            if let Some(name) = st.defs.name[row] {
                objects.remove(&name);
            }
        }
    }
    out
}
