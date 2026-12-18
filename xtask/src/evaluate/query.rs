//! Exact direct edges and ordered paths, plus evidence lines only explain exposes.

use std::collections::HashSet;

use anyhow::{Context, ensure};
use serde_json::Value;

use super::{Project, Totals, fields, positive, rule, text};

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Edge<'a> {
    symbol: &'a str,
    edge: &'a str,
    confidence: &'a str,
    file: &'a str,
    line: u64,
    col: u64,
    sites: Option<u64>,
}

fn symbol<'a>(row: &'a Value, key: &str) -> anyhow::Result<&'a str> {
    let name = text(row, key)?;
    ensure!(!name.starts_with('-') && !name.contains(char::is_whitespace), "invalid symbol {name:?}");
    Ok(name)
}

fn confidence<'a>(row: &'a Value, key: &str) -> anyhow::Result<&'a str> {
    let name = text(row, key)?;
    ensure!(matches!(name, "certain" | "likely" | "possible"), "invalid {key} {name}");
    Ok(name)
}

fn expected<'a>(project: &Project<'_>, case: &'a Value, query: &str) -> anyhow::Result<Vec<Edge<'a>>> {
    let rows = case["results"].as_array().context("missing expected results")?;
    let mut edges = Vec::with_capacity(rows.len());
    for r in rows {
        fields(r, &["symbol", "edge", "confidence", "file", "line", "col", "sites"])?;
        let edge = text(r, "edge")?;
        ensure!(matches!(edge, "call" | "dispatch") || (query == "impact" && edge == "value"), "invalid edge {edge}");
        let sites = if query == "path" || edge == "value" {
            ensure!(r.get("sites").is_none(), "no site count for paths or value references");
            None
        } else {
            Some(positive(r, "sites")?)
        };
        project.location(r, true)?;
        edges.push(Edge {
            symbol: symbol(r, "symbol")?, edge, confidence: confidence(r, "confidence")?,
            file: text(r, "file")?, line: positive(r, "line")?, col: positive(r, "col")?, sites,
        });
    }
    if query == "path" {
        let to = symbol(case, "to")?;
        ensure!(edges.last().is_none_or(|e| e.symbol == to), "path must end at {to}");
    } else {
        edges.sort_unstable();
        ensure!(edges.windows(2).all(|w| w[0] != w[1]), "duplicate edge");
    }
    Ok(edges)
}

/// The ordering of direct callers is immaterial. Every path step, including
/// both endpoints and the link to the previous step, is checked in order.
fn actual<'a>(doc: &'a Value, query: &str, target: &str, to: &str) -> anyhow::Result<Vec<Edge<'a>>> {
    ensure!(doc["query"] == query, "unexpected query document");
    let path = query == "path";
    let mut edges = Vec::new();
    let rows = doc[if path { "edges" } else { "results" }].as_array().context("missing graph rows")?;
    if path {
        ensure!(doc["graph"] == "calls" && doc["from"]["symbol"] == target && doc["to"]["symbol"] == to, "incorrect path endpoints");
        let found = doc["found"].as_bool().context("missing path status")?;
        let nodes = doc["nodes"].as_array().context("missing path nodes")?;
        if found {
            ensure!(nodes.len() == rows.len() + 1 && nodes[0]["symbol"] == target && nodes[rows.len()]["symbol"] == to, "invalid path nodes");
            ensure!(doc["summary"]["length"].as_u64() == Some(rows.len() as u64), "invalid path length");
        } else {
            ensure!(nodes.is_empty() && rows.is_empty(), "missing path with nonempty rows");
        }
    } else {
        ensure!(doc["target"]["symbol"] == target && doc["summary"]["truncated"] == false, "wrong target or truncated results");
        ensure!(doc["summary"]["results"].as_u64() == Some(rows.len() as u64), "invalid result count");
    }
    let mut counts = [0u64; 4];
    for (i, r) in rows.iter().enumerate() {
        let dispatch = r["dispatch"].as_bool().context("missing dispatch")?;
        let confidence = confidence(r, "confidence")?;
        let site = &r["site"];
        let result = if path {
            ensure!(r["from"] == doc["nodes"][i]["symbol"] && r["to"] == doc["nodes"][i + 1]["symbol"], "disconnected path");
            symbol(r, "to")?
        } else {
            ensure!(r["via"] == target && r["depth"] == 1, "expected direct edge");
            let slot = if dispatch { 3 } else { match confidence { "certain" => 0, "likely" => 1, _ => 2 } };
            counts[slot] += 1;
            symbol(r, "symbol")?
        };
        edges.push(Edge {
            symbol: result, edge: if dispatch { "dispatch" } else { "call" }, confidence,
            file: text(site, "path")?, line: positive(site, "line")?, col: positive(site, "col")?,
            sites: if path { None } else { Some(positive(r, "sites")?) },
        });
    }
    if query == "impact" {
        let refs = doc["references"].as_array().context("missing value references")?;
        ensure!(doc["summary"]["references_truncated"] == false && doc["summary"]["references"].as_u64() == Some(refs.len() as u64),
            "invalid value reference count");
        for r in refs {
            ensure!(r["edge"] == "value" && r["via"] == target, "incorrect value reference");
            let site = &r["site"];
            edges.push(Edge {
                symbol: symbol(r, "symbol")?, edge: "value", confidence: confidence(r, "confidence")?,
                file: text(site, "path")?, line: positive(site, "line")?, col: positive(site, "col")?, sites: None,
            });
        }
    }
    if !path {
        let keys = ["certain", "likely", "possible", "dispatch_only"];
        for (name, n) in keys.into_iter().zip(counts) {
            ensure!(doc["summary"][name].as_u64() == Some(n), "incorrect {name} count");
        }
        ensure!(doc["summary"]["resolved"].as_u64() == Some(counts[0] + counts[1]), "incorrect resolved count");
        edges.sort_unstable();
    }
    Ok(edges)
}

fn graph(project: &Project<'_>, case: &Value, query: &str) -> anyhow::Result<bool> {
    let path = query == "path";
    let mut cmd = project.command("analyze");
    cmd.arg(query);
    let (target, to) = if path {
        fields(case, &["query", "from", "to", "threshold", "overrides", "results", "why"])?;
        let (a, b) = (symbol(case, "from")?, symbol(case, "to")?);
        ensure!(a != b, "path expects distinct endpoints");
        cmd.args([a, b, "--node"]);
        (a, b)
    } else {
        fields(case, &["query", "target", "threshold", "overrides", "results", "why"])?;
        let target = symbol(case, "target")?;
        cmd.args([target, "--scope", "node", "--depth", "1", "--limit", "0"]);
        (target, "")
    };
    if case.get("threshold").is_some() {
        cmd.args(["--edges", confidence(case, "threshold")?]);
    }
    if let Some(v) = case.get("overrides") && !v.as_bool().context("overrides must be boolean")? {
        cmd.arg("--no-overrides");
    }
    let want = expected(project, case, query)?;
    let out = cmd.args(["--no-cache", "--output-format", "json"]).output()?;
    let status = out.status.code();
    ensure!(status == Some(0) || (path && status == Some(1)), "{query} failed: {}", String::from_utf8_lossy(&out.stderr));
    let doc: Value = serde_json::from_slice(&out.stdout)?;
    let got = actual(&doc, query, target, to)?;
    if got == want && (!path || (doc["found"] == !want.is_empty() && status == Some(i32::from(want.is_empty())))) {
        return Ok(true);
    }
    println!("  GRAPH {query} {target} · {}", text(case, "why")?);
    for (title, edges) in [("expected", want), ("actual", got)] {
        if edges.is_empty() {
            println!("    {title} no edges");
        }
        for e in edges {
            let count = e.sites.map_or(String::new(), |n| format!(" ×{n}"));
            println!("    {title} {} {} {} at {}:{}:{}{count}", e.edge, e.symbol, e.confidence, e.file, e.line, e.col);
        }
    }
    Ok(false)
}

/// Explain has no JSON output. Compare complete lines only within its Evidence
/// section, so a matching phrase in a definition or verification hint cannot pass.
fn explain(project: &Project<'_>, case: &Value) -> anyhow::Result<bool> {
    fields(case, &["query", "target", "rule", "evidence", "why"])?;
    let target = symbol(case, "target")?;
    let rule = rule(case)?;
    let lines = case["evidence"].as_array().filter(|a| !a.is_empty()).context("missing evidence lines")?;
    let mut seen = HashSet::new();
    for l in lines {
        let s = l.as_str().context("invalid evidence line")?;
        ensure!(!s.is_empty() && s.trim() == s && !s.contains(['\n', '\r']) && seen.insert(s), "invalid or duplicate evidence line");
    }
    let out = project.command("explain").args([target, "--select", rule, "--confidence", "0", "--no-cache", "--output-format", "human"]).output()?;
    ensure!(out.status.success(), "explain failed: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = std::str::from_utf8(&out.stdout)?;
    let evidence: Vec<_> = stdout.lines().map(str::trim).skip_while(|&s| s != "Evidence").skip(1).take_while(|s| !s.is_empty()).collect();
    if stdout.starts_with(&format!("{target} (")) && seen.iter().all(|s| evidence.contains(s)) {
        return Ok(true);
    }
    println!("  EXPLAIN {target} · {}\n    expected {}\n    actual   {evidence:?}", text(case, "why")?, case["evidence"]);
    Ok(false)
}

pub(super) fn run(project: &Project<'_>, cases: &[Value], total: &mut Totals) -> anyhow::Result<()> {
    let mut seen = HashSet::new();
    for case in cases {
        let query = text(case, "query")?;
        let why = text(case, "why")?;
        let threshold = case["threshold"].as_str().unwrap_or("possible");
        let overrides = case["overrides"].as_bool().unwrap_or(true);
        let key = (query, &case["target"], &case["from"], &case["to"], &case["rule"], threshold, overrides);
        ensure!(seen.insert(key), "duplicate query {case}");
        match query {
            "callers" | "callees" | "impact" | "path" => total.graphs.record(graph(project, case, query).with_context(|| format!("{query}: {why}"))?),
            "explain" => total.explanations.record(explain(project, case).with_context(|| format!("explain: {why}"))?),
            _ => anyhow::bail!("unknown query {query:?}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dispatch_is_a_distinct_edge_and_cannot_inflate_resolved_counts() {
        let mut doc = json!({
            "query":"callers", "target":{"symbol":"child"},
            "results":[{"symbol":"base","dispatch":true,"confidence":"likely","via":"child","depth":1,
                "site":{"path":"mod.py","line":5,"col":9},"sites":1}],
            "summary":{"results":1,"truncated":false,"certain":0,"likely":0,"possible":0,"resolved":0,"dispatch_only":1}
        });
        let rows = actual(&doc, "callers", "child", "").expect("valid");
        assert_eq!(rows[0].edge, "dispatch");
        doc["summary"]["resolved"] = json!(1);
        assert!(actual(&doc, "callers", "child", "").is_err());
    }

    #[test]
    fn check_path_connectivity_and_missing_path_shape() {
        let mut doc = json!({
            "query":"path","graph":"calls","from":{"symbol":"a"},"to":{"symbol":"b"},
            "found":false,"nodes":[],"edges":[],"summary":{"length":null}
        });
        assert!(actual(&doc, "path", "a", "b").expect("valid absence").is_empty());
        doc["nodes"] = json!([{"symbol":"a"},{"symbol":"b"}]);
        assert!(actual(&doc, "path", "a", "b").is_err());
        doc["found"] = json!(true);
        doc["summary"]["length"] = json!(1);
        doc["edges"] = json!([{"from":"wrong","to":"b","confidence":"certain","dispatch":false,
            "site":{"path":"mod.py","line":8,"col":5}}]);
        assert!(actual(&doc, "path", "a", "b").is_err());
        doc["edges"][0]["from"] = json!("a");
        assert_eq!(actual(&doc, "path", "a", "b").expect("connected")[0].symbol, "b");
    }
}
