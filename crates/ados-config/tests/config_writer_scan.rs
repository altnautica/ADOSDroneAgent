//! `ados_config::store` is the only code that writes the node's config document.
//!
//! A second writer loses updates (it does not hold the lock), can leave the
//! secrets in the file world-readable, and can replace a document it failed to
//! parse. This scans the production code of every crate for a file write that
//! targets the document, for a file that serialises YAML and also writes files,
//! and for an embedded script that rewrites the document.

#[path = "../../ados-protocol/tests/source_scan/mod.rs"]
mod source_scan;

use std::sync::LazyLock;

use regex::Regex;
use source_scan::{production_code, slashed, workspace_sources};

const WRITER: &str = "/ados-config/src/store.rs";

/// Files whose match is another document, with the document they write.
const OTHER_DOCUMENTS: &[(&str, &str)] = &[
    ("/ados-video/src/mediamtx/manager.rs", "mediamtx.yml"),
    (
        "/ados-control/src/routes/setup/detect/seed.rs",
        "profile.conf",
    ),
    (
        "/ados-net/src/managers/modem/status.rs",
        "the modem's own settings file",
    ),
];

/// The start of a call that creates or replaces a file.
static WRITE_CALL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:\b(?:fs::write|fs::rename|fs::copy|write_atomic\w*|write_durable|write_json\w*|File::create)|\.open)\(",
    )
    .unwrap()
});

/// An expression that names the config document.
const DOCUMENT: &str = r#"\bconfig_path\b|\bconfig_target\b|\bconfig_yaml\b|\bCONFIG_YAML\b|\bCONFIG_DEFAULT\b|\bconfig\b|config\.yaml""#;

/// A local bound to the config document's path.
static ALIAS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"let\s+(\w+)(?:\s*:[^=;]+)?\s*=\s*&?(?:Path::new\(|PathBuf::from\()?(?:\w+::)*(?:config_path\(\)|CONFIG_YAML|CONFIG_DEFAULT)\)?(?:\.\w+\(\))?;",
    )
    .unwrap()
});

/// The arguments of the call whose `(` ends at `open`, split at the top level.
fn arguments(code: &str, open: usize) -> Vec<&str> {
    let mut args = Vec::new();
    let (mut depth, mut start) = (1usize, open);
    for (i, c) in code[open..].char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    args.push(&code[start..open + i]);
                    return args;
                }
            }
            ',' if depth == 1 => {
                args.push(&code[start..open + i]);
                start = open + i + 1;
            }
            _ => {}
        }
    }
    args
}

/// Whether the file opened by the `.open(` at `at` is opened for writing.
fn opened_for_writing(code: &str, at: usize) -> bool {
    let from = code[..at].rfind("OpenOptions").unwrap_or(at);
    let chain = &code[from..at];
    chain.contains(".write(true)") || chain.contains(".append(true)")
}

/// Why `code` writes the config document, one reason per match.
fn config_writes(code: &str) -> Vec<String> {
    let code: String = code
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(|l| [l, "\n"])
        .collect();
    let mut pattern = DOCUMENT.to_string();
    for alias in ALIAS.captures_iter(&code) {
        pattern.push_str(&format!(r"|\b{}\b", &alias[1]));
    }
    let document = Regex::new(&pattern).unwrap();

    let mut reasons = Vec::new();
    let mut writes = false;
    for call in WRITE_CALL.find_iter(&code) {
        // A definition, not a call.
        if code[..call.start()].ends_with("fn ") {
            continue;
        }
        if call.as_str() == ".open(" && !opened_for_writing(&code, call.start()) {
            continue;
        }
        writes = true;
        let args = arguments(&code, call.end());
        // A rename or a copy writes its second argument, the rest their first.
        let to_second = matches!(call.as_str(), "fs::rename(" | "fs::copy(");
        let target = args.get(usize::from(to_second)).copied().unwrap_or("");
        if document.is_match(target) {
            reasons.push(format!("{}{})", call.as_str(), target.trim()));
        }
    }
    if writes && code.contains("serde_norway::to_") {
        reasons.push("serialises YAML and writes a file".to_string());
    }
    if code.contains("config.yaml") && code.contains("os.replace(") {
        reasons.push("an embedded script rewrites the config".to_string());
    }
    reasons
}

#[test]
fn only_the_store_writes_the_config_document() {
    let mut hits = Vec::new();
    let mut writer_seen = false;
    for file in &workspace_sources() {
        let path = slashed(file);
        // The dev-host end-to-end tests write fixture configs.
        if path.ends_with("_e2e.rs") {
            continue;
        }
        let Some(code) = production_code(file) else {
            continue;
        };
        let reasons = config_writes(&code);
        if path.ends_with(WRITER) {
            writer_seen = !reasons.is_empty();
            continue;
        }
        if OTHER_DOCUMENTS.iter().any(|(f, _)| path.ends_with(f)) {
            continue;
        }
        hits.extend(reasons.into_iter().map(|r| format!("{path}: {r}")));
    }
    assert!(writer_seen, "the scan no longer recognises {WRITER}");
    assert!(
        hits.is_empty(),
        "write the config document through ados_config::store (update_config, \
         update_config_text or replace_config):\n{}",
        hits.join("\n")
    );
}

#[test]
fn every_shape_of_a_second_writer_is_caught() {
    for code in [
        "write_atomic(config_path, body.as_bytes(), 0o600)?;",
        "std::fs::write(&paths.config, body)?;",
        "fs::write(\"/etc/ados/config.yaml\", body)?;",
        "std::fs::rename(&tmp, config_path)?;",
        "let target = ados_protocol::paths::config_path();\nwrite_atomic(&target, b, 0o600)?;",
        "OpenOptions::new().write(true).open(CONFIG_YAML)?;",
        "let out = serde_norway::to_string(&doc)?;\nstd::fs::rename(&tmp, path)?;",
        "const PY: &str = \"open('config.yaml'); os.replace(tmp, CONFIG)\";",
    ] {
        assert!(!config_writes(code).is_empty(), "missed: {code}");
    }
}

#[test]
fn readers_and_other_files_are_not_writers() {
    for code in [
        "std::fs::read_to_string(config_path())?;",
        "std::fs::copy(config, &copy)?;",
        "let cfg = load(&config_path());\nwrite_atomic(&sidecar, body, 0o644)?;",
        "OpenOptions::new().read(true).open(CONFIG_YAML)?;",
        "// fs::write(config_path, body)",
        "update_config(config_path, |root| Ok(()))?;",
    ] {
        assert_eq!(config_writes(code), Vec::<String>::new(), "{code}");
    }
}
