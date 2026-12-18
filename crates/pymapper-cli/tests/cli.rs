//! Black-box tests of the `pymapper` binary skeleton.

use std::process::{Command, Output};

const SUBCOMMANDS: [&str; 7] = ["check", "server", "rule", "explain", "analyze", "config", "version"];

fn pymapper(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pymapper"))
        .args(args)
        .output()
        .expect("failed to spawn pymapper binary")
}

#[test]
fn help_lists_every_subcommand() {
    let out = pymapper(&["--help"]);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let commands = stdout.split("Commands:").nth(1).expect("commands section");
    let commands = commands.split("Options:").next().expect("commands");
    let listed: Vec<&str> = commands.lines().filter_map(|l| l.split_whitespace().next()).collect();
    let mut want = SUBCOMMANDS.to_vec();
    want.push("help");
    assert_eq!(listed, want, "{stdout}");
}

#[test]
fn query_subcommands_need_their_symbols() {
    for name in ["callers", "callees", "impact", "imports", "path"] {
        let out = pymapper(&["analyze", name]);
        assert_eq!(out.status.code(), Some(2), "{name}: missing symbol is a usage error");
        assert!(out.stdout.is_empty(), "{name}: stdout must stay clean");
    }
    assert_eq!(pymapper(&["analyze", "path", "a"]).status.code(), Some(2), "path needs two symbols");
    assert_eq!(pymapper(&["analyze", "cycles", "--calls"]).status.code(), Some(2), "--calls needs --symbol");
    assert_eq!(pymapper(&["analyze", "callers", "x", "--edges", "sure"]).status.code(), Some(2), "bad --edges");
    assert_eq!(pymapper(&["analyze", "callers", "x", "--depth", "0"]).status.code(), Some(2), "depth starts at 1");
}

#[test]
fn subcommand_help_exits_0() {
    for name in SUBCOMMANDS {
        let out = pymapper(&[name, "--help"]);
        assert_eq!(out.status.code(), Some(0), "{name} --help");
    }
}

#[test]
fn version_exits_0() {
    let out = pymapper(&["--version"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("pymapper "));
}

#[test]
fn usage_errors_exit_2() {
    assert_eq!(pymapper(&[]).status.code(), Some(2), "missing subcommand");
    assert_eq!(pymapper(&["frobnicate"]).status.code(), Some(2), "unknown subcommand");
    assert_eq!(pymapper(&["check", "--no-such-flag"]).status.code(), Some(2), "unknown flag");
}

fn demo(args: &[&str]) -> Output {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/shop");
    Command::new(env!("CARGO_BIN_EXE_pymapper")).current_dir(root).env_remove("VIRTUAL_ENV")
        .args(args).output().unwrap()
}

#[test]
fn selector_sets_and_preview_are_independent() {
    let check = |args: &[&str]| {
        let result = demo(&[&["check", "-n", "--output-format", "json"][..], args].concat());
        assert_eq!(result.status.code(), Some(1), "{:?}", result);
        String::from_utf8(result.stdout).unwrap()
    };
    let stable = check(&["--all"]);
    assert_eq!(stable, check(&["--select", "ALL"]));
    assert!(!stable.contains("\"preview\":true"));
    assert!(stable.contains("PM303") && !stable.contains("PM301"));
    let preview = check(&["--preview"]);
    assert!(preview.contains("PM401") && !preview.contains("PM501"));
    let all = check(&["--all", "--preview"]);
    assert!(all.contains("PM501") && all.contains("\"preview\":true"));
    let subset = check(&["--select", "cycles", "--select", "deadcode"]);
    assert_eq!(subset, check(&["--select", "cycles,deadcode"]));
    assert_eq!(subset, check(&["--select", "PM301,PM401,PM402,PM403,PM404,PM406"]));
    assert!(subset.contains("PM301") && subset.contains("PM401") && !subset.contains("PM405"));
    assert_eq!(check(&["--select", "unused-function"]), check(&["--select", "PM401"]));
    assert_eq!(check(&["--extend-select", "duplicates", "--ignore", "complexity,contracts"]), check(&["--select", "PM501"]));
    assert_eq!(demo(&["check", "--all", "--select", "PM401"]).status.code(), Some(2));
}

#[test]
fn global_options_preserve_order_and_queries_only_accept_relevant_flags() {
    let out = demo(&["--config", "mode='library'", "-C", "services", "check", "-C", "..",
        "--config", "preview=true", "--show-settings"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("mode = \"library\"") && text.contains("preview = true"), "{text}");
    assert_eq!(demo(&["analyze", "-n", "--llm"]).stdout, demo(&["analyze", "summary", "-n", "--llm"]).stdout);
    let from_parent = demo(&["-C", "..", "analyze", "-C", "shop", "callers", "create_user", "-n"]);
    assert_eq!(from_parent.status.code(), Some(0));
    assert!(String::from_utf8(from_parent.stdout).unwrap().contains("3 callers"));
    for args in [
        &["analyze", "callers", "create_user", "--select", "PM4"][..],
        &["analyze", "summary", "--coverage", "missing"],
        &["analyze", "summary", "--limit", "1"],
        &["analyze", "path", "a", "b", "--root", "."],
        &["analyze", "--top", "3", "callers", "create_user"],
    ] {
        assert_eq!(demo(args).status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn rule_and_configuration_help() {
    let rule = pymapper(&["rule", "PM401"]);
    assert!(rule.status.success());
    assert_eq!(rule.stdout, pymapper(&["rule", "unused-function"]).stdout);
    assert!(String::from_utf8(rule.stdout).unwrap().contains("Known limitation"));
    let all = pymapper(&["rule", "--all", "--output-format", "json"]);
    assert_eq!(String::from_utf8(all.stdout).unwrap().matches("\"code\":\"PM").count(), pymapper_core::rules::all().count());
    assert_eq!(pymapper(&["rule", "PM999"]).status.code(), Some(2));
    assert_eq!(pymapper(&["version"]).stdout, pymapper(&["-V"]).stdout);
    let keys = String::from_utf8(pymapper(&["config"]).stdout).unwrap();
    assert!(keys.contains("rules.select\n"));
    let detail = String::from_utf8(pymapper(&["config", "thresholds.max-mccabe"]).stdout).unwrap();
    assert!(detail.contains("max-mccabe = 10"));
    assert_eq!(pymapper(&["config", "nosuchkey"]).status.code(), Some(2));
}
