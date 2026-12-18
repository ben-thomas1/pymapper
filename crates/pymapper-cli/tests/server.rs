//! End-to-end stdio test with an EOF after the last notification, so a
//! missing reply fails the test without leaving a server waiting for stdin.

use std::io::{BufRead, Read, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

#[test]
fn framed_requests_publish_utf16_diagnostics_and_shutdown() {
    let root = std::env::temp_dir().join(format!("pymapper-editor-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("test directory");
    let root = root.canonicalize().expect("canonical test path");
    std::fs::write(root.join("test #1.py"), "\u{feff}π='🐍'; import cafe\u{301}\n").expect("test file");
    let mut child = Command::new(env!("CARGO_BIN_EXE_pymapper"))
        .current_dir(&root).env_remove("VIRTUAL_ENV")
        .args(["server", "--isolated", "--no-cache", "--select", "PM405"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("server");
    let mut stdin = child.stdin.take().expect("stdin");
    for msg in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"rootUri":null,"capabilities":{}}}),
        json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
        // Even if a save preserves a finding's byte offset, the UTF-16
        // position may have changed. A deletion in the same batch forces a reload.
        json!({"jsonrpc":"2.0","method":"workspace/didChangeWatchedFiles","params":{"changes":[
            {"type":3, "uri":format!("file://{}/unused.py", root.display())},
            {"type":2, "uri":format!("file://{}/test%20%231.py", root.display())}
        ]}}),
        json!({"jsonrpc":"2.0","id":"client","method":"unsupported"}),
        json!({"jsonrpc":"2.0","id":3,"method":"shutdown"}),
        json!({"jsonrpc":"2.0","method":"exit"}),
    ] {
        let body = msg.to_string();
        write!(stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).expect("request");
    }
    drop(stdin);
    let out = child.wait_with_output().expect("server exit");
    let _ = std::fs::remove_dir_all(root);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let mut bytes = &out.stdout[..];
    let mut replies: Vec<Value> = Vec::new();
    while !bytes.is_empty() {
        let mut header = String::new();
        bytes.read_line(&mut header).expect("header");
        let len: usize = header.trim_end().strip_prefix("Content-Length: ").expect("length").parse().expect("byte count");
        assert!(bytes.starts_with(b"\r\n"));
        bytes = &bytes[2..];
        let mut body = vec![0; len];
        bytes.read_exact(&mut body).expect("body");
        replies.push(serde_json::from_slice(&body).expect("JSON-RPC"));
    }
    assert_eq!(replies.len(), 5, "{replies:?}");
    assert_eq!(replies[0]["result"]["capabilities"]["textDocumentSync"]["save"]["includeText"], false);
    assert_eq!(replies[1]["method"], "textDocument/publishDiagnostics");
    assert!(replies[1]["params"]["uri"].as_str().expect("URI").ends_with("/test%20%231.py"));
    let diag = &replies[1]["params"]["diagnostics"][0];
    assert_eq!(diag["code"], "PM405");
    assert_eq!(diag["range"], json!({"start":{"line":0,"character":15},"end":{"line":0,"character":20}}));
    assert_eq!(replies[2], replies[1]);
    assert_eq!(replies[3]["error"]["code"], -32601);
    assert_eq!(replies[4], json!({"jsonrpc":"2.0","id":3,"result":null}));
}
