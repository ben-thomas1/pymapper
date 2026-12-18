//! Literal launch commands. This is a bounded text scan, never a shell,
//! Docker, YAML or Make evaluator. Ignore data and comments outside commands.

use std::fs::File;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use super::{Diagnostic, DiagnosticKind, ProjectUnits, is_identifier};
use crate::intern::FxHashSet;
use crate::rules::{Pass, RuleEngine, codes::UNUSED_DEPENDENCY};

pub(crate) fn needed(engine: &RuleEngine) -> bool {
    engine.should_run(Pass::DeadCode) || engine.is_enabled(UNUSED_DEPENDENCY)
}

pub(crate) fn is_command_file(name: &[u8]) -> bool {
    matches!(name, b"Makefile" | b"makefile" | b"GNUmakefile" | b"Procfile" | b"Dockerfile" | b"Containerfile" | b"alembic.ini")
        || name.starts_with(b"Dockerfile.") || name.ends_with(b".Dockerfile")
        || (name.starts_with(b"compose.") || name.starts_with(b"docker-compose.")) && (name.ends_with(b".yml") || name.ends_with(b".yaml"))
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Commands {
    pub executables: FxHashSet<String>,
    /// Literal module or module:callable. Module-only entries include scripts.
    pub targets: FxHashSet<String>,
    /// Shell expansion can replace the callable of this module.
    pub dynamic: FxHashSet<String>,
}

/// Bound both the number of files and the total bytes, including concurrently
/// modified files. Metadata is optional. Never follow a link or read a FIFO.
pub(crate) fn read(path: &Path, buf: &mut String, budget: &mut usize) -> io::Result<()> {
    const LIMIT: usize = 128 * 1024;
    let file = File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let meta = file.metadata()?;
    let limit = LIMIT.min(*budget);
    if !meta.is_file() || meta.len() > limit as u64 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "expected a regular file within the runtime metadata size limit"));
    }
    buf.clear();
    let result = file.take(limit as u64 + 1).read_to_string(buf);
    *budget = budget.saturating_sub(buf.len().max(meta.len() as usize));
    result?;
    if buf.len() > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "runtime metadata exceeds size limit"));
    }
    Ok(())
}

pub(super) fn collect(units: &mut ProjectUnits, files: &[&Path], diags: &mut Vec<Diagnostic>) {
    let mut buf = String::new();
    let mut budget = 2 << 20;
    for (i, &path) in files.iter().enumerate() {
        if i == 128 || budget == 0 {
            diags.push(Diagnostic { kind: DiagnosticKind::Metadata, path: path.to_owned(), message: "runtime command scan reached 128 files or 2 MiB".into() });
            break;
        }
        if let Err(e) = read(path, &mut buf, &mut budget) {
            diags.push(Diagnostic { kind: DiagnosticKind::Metadata, path: path.to_owned(), message: e.to_string() });
            continue;
        }
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else { continue };
        if name == "alembic.ini" {
            let mut section = false;
            for line in buf.lines().map(str::trim) {
                if line.starts_with('[') {
                    section = line == "[alembic]";
                } else if section && let Some((key, value)) = line.split_once('=') && key.trim() == "script_location" {
                    units.add_alembic(parent, unquote(value.trim()));
                    break;
                }
            }
            continue;
        }
        let unit = units.unit_of_dir(parent.as_os_str().as_bytes());
        let test = path.strip_prefix(units.dir(0)).is_ok_and(|rel| crate::analysis::testfiles::is_test_config(rel.as_os_str().as_bytes()));
        let commands = units.commands.entry((unit, test)).or_default();
        let joined;
        let src = if buf.contains("\\\n") {
            joined = buf.replace("\\\n", " ");
            joined.as_str()
        } else {
            &buf
        };
        commands.parse(name.as_bytes(), src);
    }
}

fn dotted(s: &str) -> bool {
    s.len() <= 256 && s.split('.').all(|part| is_identifier(part.as_bytes()))
}

fn unquote(s: &str) -> &str {
    if s.len() >= 2 && s.starts_with(['\'', '"']) && s.as_bytes().first() == s.as_bytes().last() {
        &s[1..s.len()-1]
    } else {
        s
    }
}

impl Commands {
    fn parse(&mut self, name: &[u8], src: &str) {
        let mut entry = String::new();
        let mut cmd = String::new();
        if name.ends_with(b".yaml") || name.ends_with(b".yml") {
            let mut lines = src.lines().peekable();
            let (mut services, mut service, mut field) = (false, 0, 0);
            while let Some(raw) = lines.next() {
                let line = raw.trim_start();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let indent = raw.len() - line.len();
                if indent == 0 {
                    services = line.starts_with("services:");
                    service = 0;
                }
                if !services || indent == 0 {
                    continue;
                }
                if service == 0 || indent <= service {
                    self.launch(&entry, &cmd);
                    entry.clear();
                    cmd.clear();
                    service = indent;
                    field = 0;
                    continue;
                }
                if field == 0 {
                    field = indent;
                }
                if indent != field {
                    continue;
                }
                let Some((key, value)) = line.split_once(':') else { continue };
                let dst = match key.trim() {
                    "entrypoint" => &mut entry,
                    "command" => &mut cmd,
                    _ => continue,
                };
                dst.clear();
                let value = value.trim();
                if !value.is_empty() && !value.starts_with(['>', '|']) {
                    dst.push_str(unquote(value));
                } else {
                    while let Some(&next) = lines.peek() {
                        let part = next.trim_start();
                        if !part.is_empty() && next.len() - part.len() <= field {
                            break;
                        }
                        lines.next();
                        if !part.starts_with('#') {
                            dst.push(' ');
                            dst.push_str(part.strip_prefix("- ").unwrap_or(part));
                        }
                    }
                }
            }
        } else {
            for raw in src.lines() {
                let line = raw.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if matches!(name, b"Makefile" | b"makefile" | b"GNUmakefile") {
                    if raw.starts_with('\t') {
                        self.shell(line.trim_start_matches(['-', '@', '+']), 0);
                    }
                } else if name == b"Procfile" {
                    if let Some((_, args)) = line.split_once(':') {
                        self.shell(args, 0);
                    }
                } else if let Some((op, args)) = line.split_once(char::is_whitespace) {
                    if op.eq_ignore_ascii_case("FROM") {
                        entry.clear();
                        cmd.clear();
                    } else if op.eq_ignore_ascii_case("ENTRYPOINT") {
                        entry = args.to_owned();
                    } else if op.eq_ignore_ascii_case("CMD") {
                        cmd = args.to_owned();
                    } else if op.eq_ignore_ascii_case("RUN") {
                        self.shell(args, 0);
                    }
                }
            }
        }
        self.launch(&entry, &cmd);
    }

    fn launch(&mut self, entry: &str, cmd: &str) {
        if !entry.is_empty() || !cmd.is_empty() {
            self.shell(&format!("{entry} {cmd}"), 0);
        }
    }

    /// Keep quoted words together, including a literal shell script after -c.
    /// Split ordinary command lists only outside quotes.
    fn shell(&mut self, text: &str, depth: u8) {
        if depth > 2 || text.len() > 8192 {
            return;
        }
        let mut words = Vec::new();
        let mut start = 0;
        let mut quote = 0;
        for (i, c) in text.bytes().chain(std::iter::once(b';')).enumerate() {
            if quote != 0 {
                if c == quote {
                    quote = 0;
                }
                continue;
            }
            if matches!(c, b'\'' | b'"') {
                quote = c;
                continue;
            }
            let end = matches!(c, b';' | b'&' | b'|') || c == b'#' && i == start;
            if !end && !c.is_ascii_whitespace() && !matches!(c, b'[' | b']' | b',') {
                continue;
            }
            if i > start {
                if words.len() == 128 {
                    return;
                }
                words.push(unquote(&text[start..i]));
            }
            if end {
                self.invoke(&words, depth);
                words.clear();
                if c == b'#' {
                    break;
                }
            }
            start = i + 1;
        }
    }

    fn invoke(&mut self, mut words: &[&str], depth: u8) {
        while let Some((&first, rest)) = words.split_first() {
            let mut exe = first.rsplit('/').next().unwrap_or(first);
            words = rest;
            match exe {
                "env" | "exec" | "--" => continue,
                "uv" | "poetry" | "pipenv" | "pdm" | "hatch" if words.first() == Some(&"run") => {
                    words = &words[1..];
                    while let Some((flag, rest)) = words.split_first() && flag.starts_with('-') {
                        words = match *flag {
                            "--with" | "--group" | "--project" | "--python" | "--extra" | "--directory" => rest.get(1..).unwrap_or_default(),
                            _ => rest,
                        };
                    }
                    continue;
                }
                "bash" | "sh" | "dash" => {
                    if let [flags, script, ..] = words && flags.starts_with('-') && flags.ends_with('c') {
                        self.shell(script, depth + 1);
                    }
                    return;
                }
                _ if first.split_once('=').is_some_and(|(k, _)| is_identifier(k.as_bytes())) => continue,
                _ => {}
            }
            if exe.strip_prefix("python").is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit() || b == b'.')) {
                while let Some((&flag, rest)) = words.split_first() {
                    if !flag.starts_with('-') || matches!(flag, "-c" | "-m") {
                        break;
                    }
                    words = rest;
                }
                match words {
                    ["-m", module, rest @ ..] if dotted(module) => {
                        self.targets.insert(module.to_string());
                        exe = module;
                        words = rest;
                    }
                    [path, ..] if path.ends_with(".py") => return self.script(path),
                    _ => return,
                }
            } else if first.ends_with(".py") {
                return self.script(first);
            } else if !exe.is_empty() && exe.len() < 256 && exe.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
                self.executables.insert(exe.to_owned());
            }
            if matches!(exe, "uvicorn" | "gunicorn" | "hypercorn" | "daphne") {
                let mut args = words.iter().copied();
                while let Some(word) = args.next() {
                    // Option values such as "python:gunicorn_config" can
                    // otherwise look exactly like the application target.
                    if matches!(word, "-b" | "--bind" | "-c" | "--config" | "--access-logfile" | "--error-logfile"
                        | "--log-config" | "--log-file" | "--host" | "--port" | "--uds" | "--app-dir"
                        | "-w" | "--workers" | "-k" | "--worker-class" | "--chdir" | "--pythonpath" | "--env-file")
                    {
                        args.next();
                        continue;
                    }
                    let word = word.strip_suffix("()").unwrap_or(word);
                    let Some((module, attr)) = word.split_once(':') else { continue };
                    if !dotted(module) {
                        continue;
                    }
                    if dotted(attr) {
                        self.targets.insert(word.to_owned());
                        break;
                    }
                    if attr.contains('$') {
                        self.dynamic.insert(module.to_owned());
                        break;
                    }
                }
            }
            break;
        }
    }

    fn script(&mut self, path: &str) {
        let path = path.trim_start_matches("./").trim_end_matches(".py");
        let module = path.strip_prefix("src/").unwrap_or(path).replace('/', ".");
        if dotted(&module) {
            self.targets.insert(module);
        }
    }
}
