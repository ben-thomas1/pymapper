//! Literal setuptools source directories. Never execute the build script or
//! interpret arbitrary Python, environment variables or config interpolation.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::config::normalize;
use crate::extract::events::{Assign, Call, Def, DefKind, End, Import, Receiver, Visitor};
use crate::intern::FxHashMap;
use crate::lex::{Token, TokenKind as K};

pub(super) fn source_dir(path: &Path) -> io::Result<Option<PathBuf>> {
    const LIMIT: u64 = 128 * 1024;
    let mut src = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut src)?;
    if src.len() > LIMIT as usize {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "setup metadata exceeds 128 KiB"));
    }
    let dir = if path.ends_with("setup.py") {
        python(&src)
    } else {
        std::str::from_utf8(&src).ok().and_then(cfg)
    };
    let Some(dir) = dir.filter(|s| !s.is_empty()) else { return Ok(None) };
    let dir = normalize(Path::new(dir));
    Ok((!dir.is_absolute() && !dir.starts_with("..")).then_some(dir))
}

/// `[options] package_dir = <newline> = src`, or `[options.packages.find] where = src`.
fn cfg(text: &str) -> Option<&str> {
    let mut section = "";
    let mut key = "";
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.starts_with('[') {
            section = line;
            key = "";
            continue;
        }
        let value = if !raw.starts_with(char::is_whitespace) {
            let Some((k, value)) = line.split_once(['=', ':']) else { continue };
            key = k.trim();
            value.trim()
        } else {
            line
        };
        if section == "[options]" && matches!(key, "package_dir" | "package-dir")
            && let Some(dir) = value.strip_prefix('=')
        {
            return Some(dir.trim());
        }
        if section == "[options.packages.find]" && key == "where" && !value.is_empty() {
            return Some(value);
        }
    }
    None
}

/// Only a module-level call bound to setuptools.setup can supply a layout.
/// Retain the small set of relevant bindings as they were at that call.
#[derive(Default)]
struct Setup<'a> {
    src: &'a [u8],
    imports: FxHashMap<&'a [u8], &'a [u8]>,
    scope: u32,
    found: bool,
    args: Vec<Token>,
}

impl Visitor for Setup<'_> {
    fn import(&mut self, i: &Import<'_>) {
        if self.found || self.scope != 0 {
            return;
        }
        if i.star {
            self.imports.clear();
            return;
        }
        let Some(name) = i.alias.or(i.name).or_else(|| i.module.first().copied()) else { return };
        let bound = name.text(self.src);
        self.imports.remove(bound);
        if let [module] = i.module && i.level == 0 && module.text(self.src) == b"setuptools" {
            let value = i.name.unwrap_or(*module).text(self.src);
            if i.name.is_none() || matches!(value, b"setup" | b"find_packages" | b"find_namespace_packages") {
                self.imports.insert(bound, value);
            }
        }
    }

    fn def_enter(&mut self, d: &Def<'_>) {
        if !self.found && self.scope == 0 {
            self.imports.remove(d.name.text(self.src));
        }
        self.scope += 1;
    }
    fn def_exit(&mut self, _: DefKind, _: End) {
        self.scope = self.scope.saturating_sub(1);
    }
    fn lambda_enter(&mut self, _: Token) {
        self.scope += 1;
    }
    fn lambda_exit(&mut self, _: u32) {
        self.scope = self.scope.saturating_sub(1);
    }
    fn assign(&mut self, a: &Assign<'_>) {
        if !self.found && self.scope == 0 && let Some(n) = a.target.first() {
            self.imports.remove(n.text(self.src));
        }
    }
    fn call(&mut self, c: &Call<'_>) {
        if !self.found && self.scope == 0 {
            self.found = match (c.receiver, c.names) {
                (Receiver::None, [n]) => self.imports.get(n.text(self.src)).copied() == Some(b"setup"),
                (Receiver::Dotted, [m, n]) => self.imports.get(m.text(self.src)).copied() == Some(b"setuptools") && n.text(self.src) == b"setup",
                _ => false,
            };
        }
    }
    fn token(&mut self, t: Token) {
        if self.found {
            self.args.push(t);
        }
    }
}

/// Literal keyword values at the top level of the first setup(...) call.
fn python(src: &[u8]) -> Option<&str> {
    let setup = crate::extract::parse(src, Setup { src, ..Setup::default() });
    let tokens = &setup.args;
    let mut depth = 0u32;
    let text = |i: usize| tokens.get(i).map_or(&[][..], |t| t.text(src));
    for (i, t) in tokens.iter().enumerate() {
        match t.kind {
            K::LPar | K::LSqb | K::LBrace => depth += 1,
            K::RPar | K::RSqb | K::RBrace if depth <= 1 => break,
            K::RPar | K::RSqb | K::RBrace => depth -= 1,
            K::Name if depth == 1 && text(i + 1) == b"=" => {
                let mut j = i + 2;
                match t.text(src) {
                    b"package_dir" if text(j) == b"{" && matches!(text(j + 1), b"''" | b"\"\"") && text(j + 2) == b":" => j += 3,
                    b"packages" => {
                        let Some(mut finder) = setup.imports.get(text(j)).copied() else { continue };
                        if finder == b"setuptools" && text(j + 1) == b"." {
                            j += 2;
                            finder = text(j);
                        }
                        if !matches!(finder, b"find_packages" | b"find_namespace_packages") || text(j + 1) != b"(" {
                            continue;
                        }
                        j += 2;
                        if text(j) == b"where" && text(j + 1) == b"=" {
                            j += 2;
                        }
                    }
                    _ => continue,
                }
                if tokens.get(j)?.kind == K::String && matches!(text(j + 1), b"," | b"}" | b")")
                    && let [q @ (b'\'' | b'"'), value @ .., end] = text(j)
                    && q == end && !value.contains(&b'\\')
                {
                    return std::str::from_utf8(value).ok();
                }
            }
            _ => {}
        }
    }
    None
}
