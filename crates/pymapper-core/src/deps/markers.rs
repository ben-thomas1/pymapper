//! Conservative evaluation of PEP 508 dependency markers. Only positive evidence
//! enables a route. Unsupported fields, versions and malformed expressions fail closed.

use std::cell::OnceCell;
use std::fs::File;
use std::io::Read;

use crate::intern::{Interner, Sym};
use crate::roots::{Venv, normalize_name};

/// Load interpreter information only when a marker actually needs it. Never run Python.
#[derive(Default)]
struct Interpreter {
    version: Option<String>,
    full: Option<String>,
    implementation: Option<String>,
}

impl Interpreter {
    fn read(venv: Option<&Venv>) -> Interpreter {
        let Some(venv) = venv else { return Interpreter::default() };
        let version = venv.version.map(|v| v.to_string());
        let mut info = Interpreter { version, ..Interpreter::default() };
        let Ok(file) = File::open(venv.prefix.join("pyvenv.cfg")) else { return info };
        let mut cfg = String::new();
        if file.take(64 * 1024).read_to_string(&mut cfg).is_err() {
            return info;
        }
        for line in cfg.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim(), value.trim());
            match key {
                "version_info" | "version" if key == "version_info" || info.full.is_none() => {
                    let full = value.strip_suffix(".final.0").unwrap_or(value);
                    if version_parts(full).is_some_and(|(_, n)| n == 3) {
                        info.full = Some(full.to_owned());
                    }
                }
                "implementation" => info.implementation = Some(value.to_owned()),
                _ => {}
            }
        }
        info
    }
}

pub(super) struct Environment<'a> {
    venv: Option<&'a Venv>,
    interpreter: OnceCell<Interpreter>,
}

impl<'a> Environment<'a> {
    pub fn new(venv: Option<&'a Venv>) -> Environment<'a> {
        Environment { venv, interpreter: OnceCell::new() }
    }

    pub fn active(&self, marker: Option<Sym>, extras: &[Sym], names: &Interner) -> bool {
        let Some(marker) = marker else { return true };
        let raw = names.resolve(marker);
        if raw.len() > 4096 || !raw.is_ascii() {
            return false;
        }
        let Ok(text) = std::str::from_utf8(raw) else { return false };
        let mut p = Parser { rest: text.trim_ascii(), env: self, extras, names };
        p.expression(0) == Some(true) && p.rest.is_empty()
    }

    fn field(&self, key: &str) -> Option<&str> {
        let python = || self.interpreter.get_or_init(|| Interpreter::read(self.venv));
        match key {
            "python_version" => python().version.as_deref(),
            "python_full_version" => python().full.as_deref(),
            "implementation_version" if python().implementation.as_deref()?.eq_ignore_ascii_case("cpython") => python().full.as_deref(),
            "platform_python_implementation" => python().implementation.as_deref(),
            "implementation_name" => match python().implementation.as_deref()? {
                "CPython" | "cpython" => Some("cpython"),
                "PyPy" | "pypy" => Some("pypy"),
                _ => None,
            },
            "os_name" => Some("posix"),
            "sys_platform" => Some(if cfg!(target_os = "macos") { "darwin" } else { std::env::consts::OS }),
            "platform_system" if cfg!(target_os = "macos") => Some("Darwin"),
            "platform_system" if cfg!(target_os = "linux") => Some("Linux"),
            "platform_machine" if cfg!(all(target_os = "macos", target_arch = "aarch64")) => Some("arm64"),
            "platform_machine" => Some(std::env::consts::ARCH),
            _ => None,
        }
    }
}

struct Parser<'a> {
    rest: &'a str,
    env: &'a Environment<'a>,
    extras: &'a [Sym],
    names: &'a Interner,
}

impl<'a> Parser<'a> {
    fn take(&mut self, token: &str) -> bool {
        let Some(tail) = self.rest.strip_prefix(token) else { return false };
        if token.starts_with(|c: char| c.is_ascii_alphabetic()) && tail.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            return false;
        }
        self.rest = tail.trim_ascii_start();
        true
    }

    /// Evaluate AND groups before OR. Parse all branches even after a match so
    /// a malformed tail cannot silently turn into a valid requirement.
    fn expression(&mut self, depth: u8) -> Option<bool> {
        if depth > 32 {
            return None;
        }
        let (mut any, mut all) = (false, true);
        loop {
            all &= if self.take("(") {
                let inner = self.expression(depth + 1)?;
                self.take(")").then_some(inner)?
            } else {
                self.comparison()?
            };
            if self.take("and") {
                continue;
            }
            any |= all;
            if !self.take("or") {
                return Some(any);
            }
            all = true;
        }
    }

    fn operand(&mut self) -> Option<(&'a str, bool)> {
        let first = *self.rest.as_bytes().first()?;
        let quoted = matches!(first, b'"' | b'\'');
        let value = if quoted {
            let tail = &self.rest[1..];
            let end = tail.find(first as char)?;
            self.rest = &tail[end + 1..];
            let literal = &tail[..end];
            if literal.contains(['\\', '\n', '\r']) {
                return None;
            }
            literal
        } else {
            let n = self.rest.bytes().take_while(|c| c.is_ascii_alphabetic() || *c == b'_').count();
            if n == 0 {
                return None;
            }
            let (name, tail) = self.rest.split_at(n);
            self.rest = tail;
            name
        };
        self.rest = self.rest.trim_ascii_start();
        Some((value, quoted))
    }

    fn comparison(&mut self) -> Option<bool> {
        let (a, reversed) = self.operand()?;
        let op = if self.take("not") {
            self.take("in").then_some("not in")?
        } else {
            ["===", "==", "!=", ">=", "<=", "~=", "<", ">", "in"].into_iter().find(|op| self.take(op))?
        };
        let (b, quoted) = self.operand()?;
        if quoted == reversed {
            return None;
        }
        let (key, value) = if reversed { (b, a) } else { (a, b) };
        if key == "extra" {
            // Only equality is defined. Membership is monotone as new paths request extras.
            if op != "==" || value.is_empty() {
                return Some(false);
            }
            let mut normalized = Vec::new();
            normalize_name(value.as_bytes(), &mut normalized);
            return Some(self.names.get(&normalized).is_some_and(|e| self.extras.contains(&e)));
        }
        // An unavailable value proves neither equality nor inequality. A different
        // OR branch may still establish the edge.
        let field = match self.env.field(key) {
            Some(v) => v,
            None if matches!(key, "platform_release" | "platform_version" | "platform_machine" | "platform_system"
                | "python_version" | "python_full_version" | "implementation_name" | "implementation_version"
                | "platform_python_implementation") => return Some(false),
            None => return None,
        };
        let (left, right) = if reversed { (value, field) } else { (field, value) };
        if matches!(key, "python_version" | "python_full_version" | "implementation_version") {
            if matches!(op, "in" | "not in") {
                return Some(false);
            }
            return version_matches(left, op, right);
        }
        match op {
            "==" => Some(left == right),
            "!=" => Some(left != right),
            "in" => Some(right.contains(left)),
            "not in" => Some(!right.contains(left)),
            _ => None,
        }
    }
}

/// Common numeric release versions, zero-padded for comparison. Unsupported
/// prerelease and implementation-specific spellings are never guessed.
fn version_parts(s: &str) -> Option<([u32; 3], usize)> {
    let mut parts = [0; 3];
    let mut n = 0;
    for part in s.split('.') {
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *parts.get_mut(n)? = part.parse().ok()?;
        n += 1;
    }
    Some((parts, n))
}

fn version_matches(left: &str, op: &str, right: &str) -> Option<bool> {
    let (a, _) = version_parts(left)?;
    if let Some(prefix) = right.strip_suffix(".*") {
        let (b, n) = version_parts(prefix)?;
        let same = a[..n] == b[..n];
        return match op { "==" => Some(same), "!=" => Some(!same), _ => None };
    }
    let (b, n) = version_parts(right)?;
    match op {
        "===" => Some(left == right),
        "==" => Some(a == b),
        "!=" => Some(a != b),
        ">" => Some(a > b),
        ">=" => Some(a >= b),
        "<" => Some(a < b),
        "<=" => Some(a <= b),
        "~=" if n > 1 => Some(a >= b && a[..n - 1] == b[..n - 1]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_require_positive_bounded_evidence() {
        let mut names = Interner::new();
        let extras = [names.intern(b"a"), names.intern(b"b")];
        let env = Environment::new(None);
        env.interpreter.get_or_init(|| Interpreter { version: Some("3.12".to_owned()), ..Interpreter::default() });
        let mut active = |marker: &str| env.active(Some(names.intern(marker.as_bytes())), &extras, &names);
        for marker in [
            "extra == 'a' and 'B' == extra",
            "python_version >= '3.9' and python_version == '3.12.*'",
            "python_version ~= '3.10' or extra == 'a' and extra == 'c'",
            "os_name == 'posix' or platform_release == 'unknown'",
            "os_name not in 'nt,java'",
        ] {
            assert!(active(marker), "{marker}");
        }
        for marker in [
            "extra != 'missing'", "extra == ''", "extra != ''", "python_version in '3.11,3.12'",
            "python_version not in '3.9'", "python_version ~= '3.11.5'", "python_version >= '3.11rc1'",
            "os_name notin 'nt'", "platform_release != 'unknown'", "unsupported != 'x'",
            "extra == 'a' and", "extra == 'a' trailing", "(extra == 'a'", "extra == 'a' or __import__('os')",
        ] {
            assert!(!active(marker), "{marker}");
        }
        assert!(!active(&format!("{}extra == 'a'{}", "(".repeat(33), ")".repeat(33))));
        assert!(!active(&format!("{}extra == 'a'", " ".repeat(4096))));
    }
}
