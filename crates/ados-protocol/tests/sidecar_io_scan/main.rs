//! Runtime files and sockets go through one place.
//!
//! A `/run/ados` sidecar is read through `ados_protocol::sidecar::read_fresh`
//! (or `read_fresh_from`), so a file whose writer stopped is never taken for the
//! present, and every file another process reads is replaced through its
//! `write_atomic` family. These tests fail on a new function that reads and
//! parses a JSON file itself, on a new temp-file-and-rename writer, on a sidecar
//! id no registry row declares and on a socket the registry does not name.
//!
//! The lists in `allowed` hold the code that is allowed to, with what it touches. An
//! entry that no longer matches fails too, so the lists stay true.

mod allowed;
#[path = "../source_scan/mod.rs"]
mod source_scan;

use std::collections::BTreeSet;
use std::sync::LazyLock;

use ados_protocol::paths::{sidecar, SOCKETS};
use allowed::{BINDS, FOREIGN_SOCKETS, JSON_READERS, RENAMES};
use source_scan::{production_code, slashed, workspace_sources};

/// The production code of every source, comment lines blanked, by its path under
/// `crates/`.
static SOURCES: LazyLock<Vec<(String, String)>> = LazyLock::new(|| {
    workspace_sources()
        .iter()
        .filter_map(|path| {
            let code = production_code(path)?;
            let code: String = code
                .lines()
                .map(|l| {
                    if l.trim_start().starts_with("//") {
                        "\n".to_string()
                    } else {
                        format!("{l}\n")
                    }
                })
                .collect();
            let path = slashed(path);
            let at = path.rfind("/crates/").expect("under crates/") + "/crates/".len();
            Some((path[at..].to_string(), code))
        })
        .collect()
});

/// Every `fn` in `code` with the text up to the next one.
fn functions(code: &str) -> Vec<(&str, &str)> {
    let starts: Vec<usize> = code
        .match_indices("fn ")
        .map(|(i, _)| i)
        .filter(|&i| {
            let line = code[..i].rfind('\n').map_or(0, |n| n + 1);
            code[line..i]
                .split_whitespace()
                .all(|w| matches!(w, "pub" | "const" | "async" | "unsafe") || w.starts_with("pub("))
        })
        .collect();
    starts
        .iter()
        .enumerate()
        .map(|(n, &i)| {
            let end = starts.get(n + 1).copied().unwrap_or(code.len());
            let name = &code[i + 3..end];
            let stop = name
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(name.len());
            (&name[..stop], &code[i..end])
        })
        .collect()
}

fn reads_and_parses_json(body: &str) -> bool {
    const READS: &[&str] = &["fs::read(", "read_to_string(", "File::open("];
    const PARSES: &[&str] = &[
        "serde_json::from_slice",
        "serde_json::from_str",
        "from_reader(",
    ];
    READS.iter().any(|r| body.contains(r)) && PARSES.iter().any(|p| body.contains(p))
}

/// Fails with what `found` has and `allowed` has not, and the reverse.
fn assert_same(found: BTreeSet<String>, allowed: BTreeSet<String>, rule: &str) {
    let new: Vec<_> = found.difference(&allowed).collect();
    let gone: Vec<_> = allowed.difference(&found).collect();
    assert!(new.is_empty(), "{rule}\nnot on the list: {new:#?}");
    assert!(gone.is_empty(), "listed but no longer there: {gone:#?}");
}

fn files_with(needle: &str) -> BTreeSet<String> {
    SOURCES
        .iter()
        .filter(|(_, code)| code.contains(needle))
        .map(|(path, _)| path.clone())
        .collect()
}

#[test]
fn only_the_listed_functions_read_and_parse_a_json_file() {
    let mut found = BTreeSet::new();
    for (path, code) in SOURCES.iter() {
        for (name, body) in functions(code) {
            if reads_and_parses_json(body) {
                found.insert(format!("{path} {name}"));
            }
        }
    }
    assert_same(
        found,
        JSON_READERS
            .iter()
            .map(|(path, name, _)| format!("{path} {name}"))
            .collect(),
        "read a sidecar with ados_protocol::sidecar::read_fresh or read_fresh_from",
    );
}

#[test]
fn only_the_listed_files_rename_a_file() {
    assert_same(
        files_with("fs::rename("),
        RENAMES.iter().map(|(p, _)| p.to_string()).collect(),
        "replace a file with ados_protocol::sidecar::write_atomic, write_durable or write_json_atomic",
    );
}

#[test]
fn only_the_listed_files_bind_a_unix_socket_themselves() {
    assert_same(
        files_with("UnixListener::bind("),
        BINDS.iter().map(|(p, _)| p.to_string()).collect(),
        "bind a socket through ados_protocol::ipc",
    );
}

/// The string literals of `code` that end in `suffix`.
fn literals<'a>(code: &'a str, suffix: &str) -> Vec<&'a str> {
    let end = format!("{suffix}\"");
    code.match_indices(&end)
        .filter_map(|(i, _)| {
            let start = code[..i].rfind('"')? + 1;
            Some(&code[start..i + suffix.len()])
        })
        .collect()
}

#[test]
fn every_named_socket_has_a_registry_row() {
    let known: BTreeSet<&str> = SOCKETS
        .iter()
        .filter_map(|row| row.path.rsplit('/').next())
        .chain(FOREIGN_SOCKETS.iter().copied())
        .collect();
    let mut missing = Vec::new();
    for (path, code) in SOURCES.iter() {
        for literal in literals(code, ".sock") {
            let name = literal.rsplit('/').next().unwrap_or(literal);
            if name != ".sock" && !known.contains(name) {
                missing.push(format!("{path}: {name}"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "sockets named in code without a contracts.toml [[socket]] row: {missing:#?}"
    );
}

/// The registry ids the sidecar readers are called with, as literals.
fn reader_ids(code: &str) -> Vec<&str> {
    let mut ids = Vec::new();
    for (i, _) in code.match_indices("read_fresh") {
        let call = &code[i..];
        let Some(open) = call.find('(') else { continue };
        let callee = &call[..open];
        let by_path = callee.starts_with("read_fresh_from");
        let plain = callee == "read_fresh" || callee.starts_with("read_fresh::<");
        if !by_path && !plain {
            continue;
        }
        // The id is the argument before the clock: the first literal of the call
        // when the whole argument is one.
        let mut args = Vec::new();
        let (mut depth, mut start) = (0usize, open + 1);
        for (j, c) in call[open..].char_indices() {
            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth -= 1;
                    if depth == 0 {
                        args.push(call[start..open + j].trim());
                        break;
                    }
                }
                ',' if depth == 1 => {
                    args.push(call[start..open + j].trim());
                    start = open + j + 1;
                }
                _ => {}
            }
        }
        let id = args.get(usize::from(by_path)).copied().unwrap_or("");
        if let Some(id) = id.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            ids.push(id);
        }
    }
    ids
}

#[test]
fn every_sidecar_a_reader_names_is_registered() {
    let mut unknown = Vec::new();
    let mut seen = 0;
    for (path, code) in SOURCES.iter() {
        for id in reader_ids(code) {
            seen += 1;
            if sidecar(id).is_none() {
                unknown.push(format!("{path}: {id}"));
            }
        }
    }
    assert!(unknown.is_empty(), "no [[sidecar]] row: {unknown:#?}");
    assert!(seen > 40, "the scan found only {seen} reads");
}

#[test]
fn the_scan_sees_what_it_looks_for() {
    let code = r#"
pub fn a() { let t = std::fs::read(p); serde_json::from_slice(&t) }
async fn b() { std::fs::read(p) }
pub(crate) fn c() { serde_json::from_str(x) }
"#;
    let hits: Vec<_> = functions(code)
        .into_iter()
        .filter(|(_, body)| reads_and_parses_json(body))
        .map(|(name, _)| name)
        .collect();
    assert_eq!(hits, ["a"]);
    assert_eq!(
        reader_ids(
            r#"read_fresh_from::<V>(&dir.join("x"), "one", now); read_fresh("two", now); read_fresh(id, now)"#
        ),
        ["one", "two"]
    );
    assert_eq!(
        literals(r#"f("a/b.sock", "c.json")"#, ".sock"),
        ["a/b.sock"]
    );
}
