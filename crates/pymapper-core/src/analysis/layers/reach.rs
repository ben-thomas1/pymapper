//! Reverse multi-source BFS through unlisted modules. Keep just the answers for
//! edges leaving listed sources, with a bounded witness for each answer.

use std::ops::Range;

use super::Target;
use super::compile::{Compiled, Kind, NO_ROLE, Space};
use crate::graph::Graph;
use crate::index::NONE;
use crate::intern::FxHashMap;
use crate::rules::codes::{FORBIDDEN_IMPORT, INDEPENDENCE_VIOLATION, LAYER_VIOLATION};
use crate::rules::{Arg, Rule, SymbolId};

/// A shared long tail reached from many sources must not cost quadratic space.
const MAX_VIA: usize = 32;

struct Route {
    rule: Rule,
    target: Target,
    via: Range<usize>,
}

/// A bridge can lead to both a higher layer and an independent sibling.
#[derive(Default)]
pub(super) struct Reach {
    routes: FxHashMap<(u32, u32), [Option<Route>; 2]>,
    via: Vec<Arg>,
}

impl Reach {
    pub(super) fn violations(&self, source: u32, bridge: u32) -> [Option<(Rule, Target, &[Arg])>; 2] {
        let Some(routes) = self.routes.get(&(source, bridge)) else { return [None, None] };
        routes.each_ref().map(|r| r.as_ref().map(|r| (r.rule, r.target, &self.via[r.via.clone()])))
    }

    pub(super) fn heap_bytes(&self) -> usize {
        self.routes.capacity() * size_of::<((u32, u32), [Option<Route>; 2])>() + self.via.capacity() * size_of::<Arg>()
    }
}

/// First step from a module towards a listed destination. External targets follow
/// the loaded ids. Two distinct members suffice to find one other than the importer.
#[derive(Clone, Copy)]
struct Step {
    target: u32,
    next: u32,
}

const EMPTY: Step = Step { target: NONE, next: NONE };

struct Search<'a> {
    c: &'a Compiled,
    graph: &'a Graph,
    space: &'a Space,
    steps: Vec<[Step; 2]>,
    queue: Vec<(u32, u32)>,
    answers: Reach,
}

impl Search<'_> {
    fn clear(&mut self) {
        for (v, _) in self.queue.drain(..) {
            self.steps[v as usize] = [EMPTY; 2];
        }
    }

    /// Record a witness at the boundary of the contract. All intermediate modules
    /// have already been visited towards this same target.
    fn record(&mut self, rule: Rule, s: u32, d: u32, target: u32) {
        let routes = self.answers.routes.entry((s, d)).or_default();
        let route = &mut routes[usize::from(rule == INDEPENDENCE_VIOLATION)];
        if route.is_some() {
            return;
        }
        let via = &mut self.answers.via;
        let start = via.len();
        let mut v = d;
        while v != target && v != NONE {
            if via.len() - start == MAX_VIA {
                via.push(Arg::Symbol(SymbolId::NONE));
                break;
            }
            via.push(Arg::Symbol(SymbolId(self.space.nodes[v as usize])));
            let [a, b] = self.steps[v as usize];
            debug_assert!(a.target == target || b.target == target);
            v = if a.target == target { a.next } else { b.next };
        }
        let n = self.steps.len() as u32;
        let target = if target < n { Target::Module(target) } else { Target::External(target - n) };
        *route = Some(Route { rule, target, via: start..via.len() });
    }

    /// A listed predecessor is a boundary, never a relay. Unlisted predecessors
    /// are visited once, or twice for independent members.
    fn walk(&mut self, rule: Rule, roots: &[u32], external: &[(u32, u32)]) {
        let c = self.c;
        let role = |v: u32| c.slots[c.src[v as usize] as usize];
        let mut head = self.queue.len();
        self.queue.extend(roots.iter().map(|&v| (v, v)));
        for &(v, i) in external {
            if c.src[v as usize] == NO_ROLE && c.dst[v as usize] == NO_ROLE {
                let target = self.steps.len() as u32 + i;
                self.steps[v as usize][0] = Step { target, next: NONE };
                self.queue.push((v, target));
            }
        }
        while head < self.queue.len() {
            let (u, target) = self.queue[head];
            head += 1;
            for &p in self.graph.pred(u) {
                if c.src[p as usize] != NO_ROLE {
                    if u == target {
                        continue; // Direct imports are checked at their own rows.
                    }
                    let violates = if rule == FORBIDDEN_IMPORT {
                        true
                    } else {
                        let (src, dst) = (role(p), role(target));
                        src.group == dst.group && if rule == LAYER_VIOLATION {
                            dst.layer < src.layer
                        } else {
                            dst.layer == src.layer && src.member != dst.member
                        }
                    };
                    if violates {
                        self.record(rule, p, u, target);
                    }
                    continue;
                }
                if !c.dst.is_empty() && c.dst[p as usize] != NO_ROLE {
                    continue;
                }
                let [first, other] = &mut self.steps[p as usize];
                let step = Step { target, next: u };
                if first.target == NONE {
                    *first = step;
                } else if rule == INDEPENDENCE_VIOLATION && other.target == NONE && role(first.target).member != role(target).member {
                    *other = step;
                } else {
                    continue;
                }
                self.queue.push((p, target));
            }
        }
    }

    fn layers(&mut self, groups: u32, layers: u32, siblings: bool) {
        let c = self.c;
        let layers = layers as usize;
        let mut buckets = vec![Vec::new(); groups as usize * layers];
        for (v, &slot) in c.src.iter().enumerate() {
            if slot != NO_ROLE {
                let s = c.slots[slot as usize];
                buckets[s.group as usize * layers + s.layer as usize].push(v as u32);
            }
        }
        for group in buckets.chunks_exact(layers) {
            // Highest first. Preserve visited marks across layers so only the
            // highest reachable destination wins PM302.
            for roots in group {
                self.walk(LAYER_VIOLATION, roots, &[]);
            }
            self.clear();
            if siblings {
                // Each sibling layer is its own independence contract. Reuse
                // the same queue and steps even when a bridge reaches many layers.
                for roots in group {
                    let member = |v: u32| c.slots[c.src[v as usize] as usize].member;
                    if roots.iter().any(|&v| member(v) != member(roots[0])) {
                        self.walk(INDEPENDENCE_VIOLATION, roots, &[]);
                        self.clear();
                    }
                }
            }
        }
    }
}

pub(super) fn build(c: &Compiled, graph: &Graph, space: &Space, external: &[(u32, u32)]) -> Reach {
    let mut search = Search {
        c, graph, space, steps: vec![[EMPTY; 2]; space.len()], queue: Vec::new(), answers: Reach::default(),
    };
    match c.kind {
        Kind::Layers { groups, layers, siblings } => search.layers(groups, layers, siblings),
        Kind::Independence | Kind::Forbidden => {
            let (rule, roles) = if c.kind == Kind::Independence { (INDEPENDENCE_VIOLATION, &c.src) } else { (FORBIDDEN_IMPORT, &c.dst) };
            let roots: Vec<u32> = (0..roles.len() as u32).filter(|&v| roles[v as usize] != NO_ROLE).collect();
            search.walk(rule, &roots, external);
        }
    }
    search.answers
}
