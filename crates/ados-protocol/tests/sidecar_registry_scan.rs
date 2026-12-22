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

mod source_scan;

use ados_protocol::paths::SIDECARS;
use source_scan::{production_code, slashed, strip_cfg_test, workspace_sources};

/// Test-only names that deliberately point at a file no service writes.
const FIXTURE_PREFIX: &str = "does-not-exist-";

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
    let mut missing = Vec::new();
    for file in &workspace_sources() {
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
            missing.push(format!("{}: {name}", slashed(file)));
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

#[test]
fn no_crate_resolves_run_dir_or_config_on_its_own() {
    let mut hits = Vec::new();
    for file in &workspace_sources() {
        let Some(body) = production_code(file) else {
            continue;
        };
        for (n, line) in body.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            if FORBIDDEN.iter().any(|m| code.contains(m)) {
                hits.push(format!("{}:{}: {}", slashed(file), n + 1, code));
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
