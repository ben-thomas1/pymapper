//! PM602 evidence beyond Python imports. Scope commands like imports, to
//! the nearest unit with declarations. Read entry points only for candidates.

use super::{HygieneCtx, names};
use crate::index::NONE;
use crate::intern::{FxHashMap, FxHashSet, Interner, Sym};
use crate::roots::{DistId, Distributions, Origin, normalize_name, runtime};

pub(super) struct Usage<'a> {
    pub explicit: FxHashSet<Sym>,
    commands: FxHashSet<(u32, &'a str)>,
    points: FxHashMap<DistId, EntryPoints>,
    budget: usize,
    buf: String,
    pub reads: u32,
}

#[derive(Default)]
struct EntryPoints {
    commands: Vec<String>,
    plugin: bool,
}

pub(super) enum Installed {
    Command,
    Plugin,
    Other,
}

impl<'a> Usage<'a> {
    pub fn new(cx: &HygieneCtx<'a>, names: &Interner, used: &mut FxHashSet<(u32, Sym)>) -> Self {
        let mut norm = Vec::new();
        let mut commands = FxHashSet::default();
        let explicit = cx.runtime_dependencies.iter().filter_map(|name| {
            normalize_name(name.as_bytes(), &mut norm);
            names.get(&norm)
        }).collect();
        for unit in 0..cx.units.len() {
            let u = cx.decls.effective(unit);
            if u == NONE {
                continue;
            }
            let cmd = [false, true].map(|test| cx.units.commands.get(&(unit, test)));
            for cmd in cmd.iter().flatten() {
                for name in &cmd.executables {
                    commands.insert((u, name.as_str()));
                    normalize_name(name.as_bytes(), &mut norm);
                    if let Some(n) = names.get(&norm) {
                        used.insert((u, n));
                    }
                }
            }
            let scripts = cx.units.scripts(unit);
            for target in scripts.iter().chain(cmd.into_iter().flatten().flat_map(|c| c.targets.iter().chain(&c.dynamic))) {
                let module = target.split([':', '[']).next().unwrap_or("").trim();
                if module.is_empty() || cx.ix.find(module.as_bytes()).and_then(|m| cx.ix.file(m))
                    .is_some_and(|f| cx.ix.file_origin(f) == Origin::FirstParty)
                {
                    continue;
                }
                let top = module.split('.').next().unwrap_or("").as_bytes();
                let providers = cx.dists.providers(top);
                if !providers.is_empty() {
                    for &d in providers {
                        if let Some(n) = names.get(cx.dists.normalized_name(d)) {
                            used.insert((u, n));
                        }
                    }
                } else {
                    let mut mark = |d: &[u8]| {
                        normalize_name(d, &mut norm);
                        if let Some(n) = names.get(&norm) {
                            used.insert((u, n));
                        }
                    };
                    match names::distributions_of(top) {
                        Some(names::Known::Table(rows)) => rows.iter().for_each(|(_, d)| mark(d.as_bytes())),
                        Some(names::Known::Guess(d)) => mark(d),
                        None => {}
                    }
                }
            }
        }
        Self { explicit, commands, points: FxHashMap::default(), budget: 2 << 20, buf: String::new(), reads: 0 }
    }

    pub fn installed(&mut self, dists: &Distributions, d: DistId, unit: u32) -> Installed {
        if self.points.len() >= 128 && !self.points.contains_key(&d) {
            return Installed::Other;
        }
        let points = self.points.entry(d).or_insert_with(|| {
            let mut points = EntryPoints::default();
            if self.budget == 0 || runtime::read(&dists.info_path(d).join("entry_points.txt"), &mut self.buf, &mut self.budget).is_err() {
                return points;
            }
            self.reads += 1;
            let mut group = "";
            for raw in self.buf.lines() {
                let line = raw.trim();
                if line.starts_with('[') && line.ends_with(']') {
                    group = line[1..line.len()-1].trim();
                    continue;
                }
                if group.is_empty() || line.starts_with(['#', ';']) {
                    continue;
                }
                let Some((key, value)) = line.split_once('=') else { continue };
                if value.trim().is_empty() || key.trim().is_empty() {
                    continue;
                }
                if matches!(group, "console_scripts" | "gui_scripts") {
                    points.commands.push(key.trim().to_owned());
                } else {
                    points.plugin = true;
                }
            }
            points
        });
        if points.commands.iter().any(|c| self.commands.contains(&(unit, c.as_str()))) {
            Installed::Command
        } else if points.plugin {
            Installed::Plugin
        } else {
            Installed::Other
        }
    }
}
