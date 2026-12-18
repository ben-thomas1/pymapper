//! Saved-project diagnostics over LSP 3.17 on stdio. The client tells us
//! about saves. Only the check/watch session owns the disk snapshot.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, ensure};
use pymapper_core::config::{Overrides, normalize};
use pymapper_core::extract::{line_starts, notebook};
use pymapper_core::output::{Incomplete, Report};
use pymapper_core::rules::{Rule, Severity};
use pymapper_core::watch::{Batch, ProjectWatch};
use serde_json::{Value, json};

use super::{Keep, Setup, watch};
use crate::cmd::config::AnalysisArgs;
use crate::pipeline;

#[derive(PartialEq)]
struct Issue {
    rule: Rule,
    line: u32,
    col: u32,
    message: String,
}

type Diagnostics = BTreeMap<PathBuf, Vec<Issue>>;

struct Workspace {
    root: PathBuf,
    options: Overrides,
    threads_started: bool,
    active: Option<(Setup, watch::Session, ProjectWatch)>,
}

impl Workspace {
    fn check(&mut self, files: &mut [PathBuf], deleted: bool) -> anyhow::Result<Option<(Diagnostics, Incomplete)>> {
        let mut reload = files.is_empty() || self.active.is_none();
        if !reload && let Some((setup, session, paths)) = &mut self.active {
            for file in files.iter_mut() {
                *file = paths.event_path(file);
            }
            files.sort_unstable();
            let batch = Batch::files(files.iter().map(PathBuf::as_path));
            let changes = session.classify(paths, &batch, None);
            // A stale baseline would hide fresh diagnostics. Validate it with
            // the rest of the settings and surface errors to the editor.
            reload = deleted || changes.reload || changes.baseline;
            if !reload && session.update(setup, &changes, None).is_none() {
                return Ok(None);
            }
        }
        if reload {
            self.active = None;
            let setup = watch::load_setup(&self.root, &self.options, false, None)?;
            if !self.threads_started {
                pipeline::configure_threads(setup.config().threads)?;
                self.threads_started = true;
            }
            let paths = ProjectWatch::new(&setup.loaded.project, setup.config());
            let session = watch::Session::load(&setup, None);
            self.active = Some((setup, session, paths));
        }
        let (setup, session, _) = self.active.as_ref().expect("loaded");
        let input = session.input();
        let a = setup.analyse(&input, None, false, Keep::default())?;
        let status = setup.incomplete(&input, a.files_checked, a.hygiene.as_ref());
        let ctx = setup.context(input.ix, a.hygiene.as_ref(), false);
        let mut report = Report::new(&a.findings, &*ctx);
        if let Some(baseline) = &setup.baseline {
            report.apply_baseline(baseline);
        }
        let mut out = Diagnostics::new();
        for f in report.iter() {
            let Some(path) = ctx.source_path(f.loc.file) else { continue };
            if notebook::is_notebook(path) { continue; }
            let mut message = String::new();
            report.message(f, &mut message);
            out.entry(path.to_owned()).or_default().push(Issue { rule: f.rule, line: f.loc.line, col: f.loc.col, message });
        }
        Ok(Some((out, status)))
    }
}

// Framing is independent of JSON. Bound both the header and the advertised
// length before allocating the body. A missing delimiter must not eat a stream.
fn read(input: &mut impl BufRead, buf: &mut Vec<u8>) -> anyhow::Result<bool> {
    let mut len = None;
    let mut left = 8192;
    loop {
        buf.clear();
        let n = input.take(left).read_until(b'\n', buf)?;
        if n == 0 && left == 8192 { return Ok(false); }
        ensure!(buf.ends_with(b"\r\n") && buf.is_ascii(), "invalid LSP header");
        left -= n as u64;
        if buf == b"\r\n" { break; }
        let (name, value) = std::str::from_utf8(buf)?.split_once(':').context("invalid LSP header")?;
        if name.eq_ignore_ascii_case("Content-Length") {
            ensure!(len.is_none(), "duplicate Content-Length");
            len = Some(value.trim().parse::<usize>()?);
        }
    }
    let n = len.context("missing Content-Length")?;
    ensure!(n <= 16 << 20, "LSP message exceeds 16 MiB");
    buf.resize(n, 0);
    input.read_exact(buf)?;
    Ok(true)
}

fn send(output: &mut impl Write, message: Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(&message)?;
    write!(output, "Content-Length: {}\r\n\r\n", bytes.len())?;
    output.write_all(&bytes)?;
    output.flush()
}

fn path(uri: &str) -> Option<PathBuf> {
    let local = uri.strip_prefix("file://")?;
    let local = local.strip_prefix("localhost").unwrap_or(local);
    if !local.starts_with('/') || local.contains(['?', '#']) { return None; }
    let mut raw = Vec::with_capacity(local.len());
    let mut rest = local.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        if b == b'%' {
            let hex = tail.get(..2)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) { return None; }
            let hex = std::str::from_utf8(hex).ok()?;
            raw.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &tail[2..];
        } else {
            raw.push(b);
            rest = tail;
        }
    }
    if raw.contains(&0) { return None; }
    Some(normalize(Path::new(OsStr::from_bytes(&raw))))
}

fn uri(path: &Path) -> String {
    use std::fmt::Write;
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn publish(output: &mut impl Write, file: &Path, issues: &[Issue]) -> io::Result<()> {
    let mut rows = Vec::with_capacity(issues.len());
    if !issues.is_empty() && let Ok(src) = std::fs::read(file) && src.len() <= pymapper_core::lex::MAX_SOURCE_LEN {
        let mut starts = vec![0];
        line_starts(&src, &mut starts);
        for issue in issues {
            let line = issue.line.saturating_sub(1);
            let Some(&start) = starts.get(line as usize) else { continue };
            let end = starts.get(line as usize + 1).map_or(src.len(), |&n| n as usize);
            let text = &src[start as usize..end];
            let byte = (issue.col.saturating_sub(1) as usize).min(text.len());
            let prefix = &text[..byte];
            let prefix = if line == 0 { prefix.strip_prefix(b"\xef\xbb\xbf").unwrap_or(prefix) } else { prefix };
            let col = String::from_utf8_lossy(prefix).encode_utf16().count();
            let suffix = String::from_utf8_lossy(&text[byte..]);
            // Match the lexer on non-ASCII identifier bytes, including
            // combining marks in the original spelling.
            let mut width: usize = suffix.chars()
                .take_while(|c| !c.is_ascii() || *c == '_' || c.is_ascii_alphanumeric())
                .map(char::len_utf16).sum();
            if width == 0 {
                width = suffix.chars().next().filter(|c| !matches!(c, '\r' | '\n')).map_or(0, char::len_utf16);
            }
            let severity = match issue.rule.def().severity { Severity::Error => 1, Severity::Warning => 2, Severity::Info => 3 };
            rows.push(json!({
                "range": {"start":{"line":line,"character":col}, "end":{"line":line,"character":col+width}},
                "code":issue.rule.to_string(), "severity":severity, "source":"pymapper", "message":issue.message
            }));
        }
    }
    send(output, json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics",
                       "params":{"uri":uri(file),"diagnostics":rows}}))
}

pub fn run(args: AnalysisArgs) -> anyhow::Result<ExitCode> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut workspace = Workspace {
        root: std::env::current_dir()?, options: args.overrides(Vec::new()), threads_started: false, active: None,
    };
    let mut previous = Diagnostics::new();
    let mut last_status = Incomplete::default();
    let mut initialized = false;
    let mut shutdown = false;
    let mut buf = Vec::new();
    while read(&mut input, &mut buf)? {
        let Ok(msg) = serde_json::from_slice::<Value>(&buf) else {
            send(&mut output, json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}))?;
            continue;
        };
        let id = &msg["id"];
        let method = msg["method"].as_str().unwrap_or_default();
        let params = &msg["params"];
        let mut files = Vec::new();
        let mut deleted = false;
        let error = |code: i32, message: &str| json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}});
        let request = msg.get("id").is_some();
        if msg["jsonrpc"] != "2.0" || method.is_empty() || (request && !id.is_string() && !id.is_i64()) {
            send(&mut output, json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid request"}}))?;
            continue;
        }
        match method {
            "exit" if !request => return Ok(if shutdown { ExitCode::SUCCESS } else { ExitCode::FAILURE }),
            _ if shutdown => {
                if request {
                    send(&mut output, error(-32600, "Server shut down"))?;
                }
                continue;
            }
            "initialize" if request && !initialized => {
                if !crate::settings().changed_dir {
                    let folders = params["workspaceFolders"].as_array();
                    if folders.is_some_and(|f| f.len() > 1) {
                        send(&mut output, error(-32602, "Use one pymapper server per workspace folder"))?;
                        continue;
                    }
                    let uri = folders.and_then(|f| f.first()).map(|f| &f["uri"]).unwrap_or(&params["rootUri"]);
                    let root = if !uri.is_null() {
                        uri.as_str().and_then(path)
                    } else if let Some(p) = params["rootPath"].as_str() {
                        Some(PathBuf::from(p))
                    } else {
                        Some(workspace.root.clone())
                    };
                    let Some(root) = root.filter(|p| p.is_absolute() && p.is_dir()) else {
                        send(&mut output, error(-32602, "Expected a local workspace directory"))?;
                        continue;
                    };
                    workspace.root = normalize(&root);
                }
                initialized = true;
                send(&mut output, json!({"jsonrpc":"2.0","id":id,"result":{
                    "serverInfo":{"name":"pymapper","version":env!("CARGO_PKG_VERSION")},
                    "capabilities":{"positionEncoding":"utf-16","textDocumentSync":{"openClose":false,"change":0,"save":{"includeText":false}}}
                }}))?;
                continue;
            }
            _ if !initialized => {
                if request {
                    send(&mut output, error(-32002, "Server not initialized"))?;
                }
                continue;
            }
            "initialize" if request => {
                send(&mut output, error(-32600, "Server already initialized"))?;
                continue;
            }
            "shutdown" if request => {
                shutdown = true;
                send(&mut output, json!({"jsonrpc":"2.0","id":id,"result":null}))?;
                continue;
            }
            _ if request => {
                send(&mut output, error(-32601, "Method not found"))?;
                continue;
            }
            "initialized" | "workspace/didChangeConfiguration" => {}
            "textDocument/didSave" => {
                let Some(saved) = params["textDocument"]["uri"].as_str().and_then(path) else { continue };
                files.push(saved);
            }
            "workspace/didChangeWatchedFiles" => {
                let Some(changes) = params["changes"].as_array() else { continue };
                files.extend(changes.iter().filter_map(|c| c["uri"].as_str().and_then(path)));
                if files.is_empty() { continue; }
                // LSP does not identify deleted directories. A deletion may
                // remove several sources and project manifests at once.
                // Keep the edited paths so we resend their ranges even
                // when the line, byte column and message stayed identical.
                deleted = changes.iter().any(|c| c["type"] == 3);
            }
            _ => continue,
        }
        let (current, status) = match workspace.check(&mut files, deleted) {
            Ok(Some(rows)) => rows,
            Ok(None) => continue,
            Err(e) => {
                workspace.active = None;
                send(&mut output, json!({"jsonrpc":"2.0","method":"window/showMessage",
                                         "params":{"type":1,"message":format!("pymapper: {e:#}")}}))?;
                (Diagnostics::new(), Incomplete::default())
            }
        };
        if status.any() && status != last_status {
            let message = if status.empty {
                "No Python files checked.".to_owned()
            } else {
                format!("Partial analysis. Files with syntax or notebook issues: {}. Read errors: {}. Walk errors: {}. Skipped targets: {}.",
                    status.parse_files, status.read_errors, status.walk_errors, status.skipped_targets)
            };
            send(&mut output, json!({"jsonrpc":"2.0","method":"window/showMessage","params":{"type":2,"message":message}}))?;
        }
        last_status = status;
        for file in previous.keys().filter(|p| !current.contains_key(*p)) {
            publish(&mut output, file, &[])?;
        }
        for (file, issues) in &current {
            if previous.get(file) != Some(issues) || files.binary_search(file).is_ok() {
                publish(&mut output, file, issues)?;
            }
        }
        previous = current;
    }
    Ok(if shutdown { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_uris_round_trip_and_reject_malformed_or_remote_paths() {
        let p = Path::new("/tmp/space + #/π🐍.py");
        assert_eq!(path(&uri(p)).as_deref(), Some(p));
        assert_eq!(path("file://localhost/a%20b.py").as_deref(), Some(Path::new("/a b.py")));
        for s in ["file://host/a", "file:///a/%", "file:///a%xx", "file:///bad%00", "file:///a#1", "untitled:test.py"] {
            assert!(path(s).is_none(), "{s}");
        }
    }

    #[test]
    fn invalid_frames_fail_before_allocating_large_bodies() {
        for bad in [
            "Content-Length: 900000000\r\n\r\n",
            "Content-Length: 1\r\nContent-Length: 2\r\n\r\n{}",
            "Content-Type: text/plain\r\n\r\n",
            "Content-Length: 10\r\n\r\n{}",
        ] {
            let mut buffer = Vec::new();
            assert!(read(&mut bad.as_bytes(), &mut buffer).is_err());
            assert!(buffer.capacity() <= 8192);
        }
    }
}
