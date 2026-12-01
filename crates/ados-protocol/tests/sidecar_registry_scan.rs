//! Every sidecar a crate names by literal has a registry row, and no crate
//! resolves the run directory or the agent config on its own.
//!
//! Scans `crates/**/*.rs` for `run_dir().join(..)` / `run_path(..)` calls and
//! `/run/ados/...` string literals that name a `.json` file, and asserts each
//! file name matches a `[[sidecar]]` row of `contracts.toml` (through the
//! generated `ados_protocol::paths::SIDECARS`). A sidecar added without a
//! registry row fails here, so its path, writer and freshness window cannot go
//! untracked.
//!
//! A second scan fails on any `"/run/ados` literal or `ADOS_RUN_DIR` /
//! `ADOS_CONFIG` env read in production code outside the generated
//! `ados_protocol::paths`: every path goes through `run_dir`, `run_path`,
//! `config_path` or a typed accessor there.

use std::path::{Path, PathBuf};

use ados_protocol::paths::SIDECARS;

/// Test-only names that deliberately point at a file no service writes.
const FIXTURE_PREFIX: &str = "does-not-exist-";

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if name != "target" && name != ".git" {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Every `.json` file name named after `marker` in `text`, where the name runs
/// to the next `"`.
fn names_after<'a>(text: &'a str, marker: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(marker) {
        rest = &rest[i + marker.len()..];
        if let Some(end) = rest.find('"') {
            let name = &rest[..end];
            if name.ends_with(".json") && !name.contains('/') {
                out.push(name);
            }
        }
    }
    out
}

/// Whether `name` is the file of a registered sidecar. A templated row
/// (`config-status-<service>.json`) matches any name with its prefix and suffix.
fn registered(name: &str) -> bool {
    SIDECARS.iter().any(|row| {
        let file = row.path.rsplit('/').next().unwrap_or(row.path);
        match (file.find('<'), file.find('>')) {
            (Some(open), Some(close)) => {
                let (prefix, suffix) = (&file[..open], &file[close + 1..]);
                name.len() > prefix.len() + suffix.len()
                    && name.starts_with(prefix)
                    && name.ends_with(suffix)
            }
            _ => file == name,
        }
    })
}

#[test]
fn every_named_sidecar_has_a_registry_row() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .to_path_buf();
    let mut files = Vec::new();
    rust_files(&crates, &mut files);
    assert!(
        files.len() > 100,
        "scan found too few sources under {crates:?}"
    );

    let mut missing = Vec::new();
    for file in &files {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        let names = names_after(&text, "run_dir().join(\"")
            .into_iter()
            .chain(names_after(&text, "run_path(\""))
            .chain(names_after(&text, "\"/run/ados/"));
        for name in names {
            if name.starts_with(FIXTURE_PREFIX) || registered(name) {
                continue;
            }
            missing.push(format!("{}: {name}", file.display()));
        }
    }
    assert!(
        missing.is_empty(),
        "sidecars named in code without a contracts.toml [[sidecar]] row:\n{}",
        missing.join("\n")
    );
}

#[test]
fn templated_rows_match_by_prefix_and_suffix() {
    assert!(registered("config-status-ados-radio.json"));
    assert!(!registered("config-status-.json"));
    assert!(registered("wfb-stats.json"));
    assert!(!registered("not-a-sidecar.json"));
}

/// The markers a production source may not carry: the run-dir literal and the
/// env reads `ados_protocol::paths` owns.
const FORBIDDEN: &[&str] = &[
    "\"/run/ados",
    "var(\"ADOS_RUN_DIR\")",
    "var_os(\"ADOS_RUN_DIR\")",
    "var(\"ADOS_CONFIG\")",
    "var_os(\"ADOS_CONFIG\")",
    "var(\"ADOS_ETC_DIR\")",
    "var_os(\"ADOS_ETC_DIR\")",
];

/// Whether `path` is test, bench, example or generator source, or a generated
/// file, all of which may name the default paths.
fn exempt(path: &Path, text: &str) -> bool {
    // Forward slashes on every host, so the directory checks below match a
    // Windows path too.
    let s = path.to_string_lossy().replace('\\', "/");
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    text.starts_with("// @generated")
        || s.contains("/ados-capabilities-codegen/")
        || s.contains("/tests/")
        || s.contains("/benches/")
        || s.contains("/examples/")
        || name == "tests.rs"
        || name == "build.rs"
        || name.ends_with("_tests.rs")
        || name.ends_with("_test.rs")
        || name.starts_with("tests_")
        || name == "test_support.rs"
}

/// `text` with every test-only item (`#[cfg(test)]`, or `#[cfg(all(test, unix))]`
/// for a test that needs a Unix host) removed: the item runs to its `;` or to
/// the brace that closes its first `{`.
fn strip_cfg_test(text: &str) -> String {
    const ATTRS: [&str; 2] = ["#[cfg(test)]", "#[cfg(all(test, unix))]"];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((i, attr)) = ATTRS
        .iter()
        .filter_map(|a| rest.find(a).map(|i| (i, *a)))
        .min_by_key(|(i, _)| *i)
    {
        out.push_str(&rest[..i]);
        let item = &rest[i + attr.len()..];
        let (semi, brace) = (item.find(';'), item.find('{'));
        let end = match (semi, brace) {
            (Some(s), Some(b)) if s < b => s + 1,
            (_, Some(b)) => {
                let mut depth = 0usize;
                let mut close = item.len();
                for (j, c) in item[b..].char_indices() {
                    match c {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                close = b + j + 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                close
            }
            (Some(s), None) => s + 1,
            (None, None) => item.len(),
        };
        rest = &item[end..];
    }
    out.push_str(rest);
    out
}

#[test]
fn no_crate_resolves_run_dir_or_config_on_its_own() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .to_path_buf();
    let mut files = Vec::new();
    rust_files(&crates, &mut files);
    let mut hits = Vec::new();
    for file in &files {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        if exempt(file, &text) {
            continue;
        }
        let body = strip_cfg_test(&text);
        for (n, line) in body.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            if FORBIDDEN.iter().any(|m| code.contains(m)) {
                hits.push(format!("{}:{}: {}", file.display(), n + 1, code));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "resolve paths through ados_protocol::paths (run_dir, run_path, config_path, \
         or a typed accessor), not a literal or an env read:\n{}",
        hits.join("\n")
    );
}

#[test]
fn cfg_test_items_are_stripped() {
    let src = "a\n#[cfg(test)]\nmod t { fn f() { \"/run/ados/x\"; } }\nb\n#[cfg(test)]\nconst X: &str = \"/run/ados\";\nc";
    let out = strip_cfg_test(src);
    assert!(!out.contains("/run/ados"), "{out}");
    assert!(out.contains('a') && out.contains('b') && out.contains('c'));
}
