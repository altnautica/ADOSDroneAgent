//! Reading the workspace's own sources, shared by the tests that lint them.

use std::path::{Path, PathBuf};

/// Every `.rs` file under the workspace's `crates/` directory.
pub fn workspace_sources() -> Vec<PathBuf> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir");
    let mut files = Vec::new();
    rust_files(crates, &mut files);
    assert!(
        files.len() > 100,
        "scan found too few sources under {crates:?}"
    );
    files
}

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

/// `path` with forward slashes on every host.
pub fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The production code of the source at `path`, or `None` when the whole file
/// is test, bench, example, generator or generated source.
pub fn production_code(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    (!exempt(path, &text)).then(|| strip_cfg_test(&text))
}

fn exempt(path: &Path, text: &str) -> bool {
    let s = slashed(path);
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
pub fn strip_cfg_test(text: &str) -> String {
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
