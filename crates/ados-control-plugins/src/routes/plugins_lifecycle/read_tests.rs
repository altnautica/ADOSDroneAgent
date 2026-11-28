//! The bundled catalog pins published GitHub release assets.

use std::collections::BTreeSet;

use super::{bundled_catalog, BUNDLED_CATALOG};

const RELEASE_BASE: &str = "https://github.com/altnautica/ADOSExtensions/releases/download/";

/// Every entry points at a `<ext>-v<version>` release of ADOSExtensions whose
/// asset is `<id>-<version>.signed.adosplug`, pinned by a sha256. This is the
/// shape `scripts/sync-plugin-catalog.py` writes; a hand edit that breaks it
/// (an old tag scheme, a mismatched version, a missing pin) fails here.
#[test]
fn bundled_catalog_entries_are_pinned_github_release_assets() {
    let catalog = bundled_catalog();
    assert!(
        catalog.error.is_none(),
        "catalog does not parse: {:?}",
        catalog.error
    );
    let plugins = &catalog.plugins;
    assert!(!plugins.is_empty());

    let mut ids = BTreeSet::new();
    for entry in plugins {
        let id = entry.id.as_str();
        assert!(ids.insert(id), "{id}: listed twice");
        let version = entry.version.as_str();

        let sha = entry.archive_sha256.as_str();
        assert!(
            sha.len() == 64
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{id}: archive_sha256 {sha:?} is not 64 lowercase hex digits"
        );

        let url = entry.download_url.as_str();
        let rest = url
            .strip_prefix(RELEASE_BASE)
            .unwrap_or_else(|| panic!("{id}: {url} is not an ADOSExtensions release asset"));
        let (tag, file) = rest
            .split_once('/')
            .unwrap_or_else(|| panic!("{id}: {url} has no tag segment"));
        assert!(
            !file.contains('/'),
            "{id}: tag {tag:?} is not a single path segment"
        );
        assert!(
            tag.ends_with(&format!("-v{version}")),
            "{id}: tag {tag} does not name version {version}"
        );
        assert!(
            file.ends_with(&format!("-{version}.signed.adosplug")),
            "{id}: asset {file} does not end -{version}.signed.adosplug"
        );
        assert_eq!(
            file,
            format!("{id}-{version}.signed.adosplug"),
            "{id}: asset name"
        );
    }
}

/// The typed catalog answers the bundled file byte for byte as its parsed
/// JSON value serializes (sorted keys, no key dropped), so typing the route
/// changed nothing on the wire.
#[test]
fn the_typed_catalog_serializes_as_the_bundled_file() {
    let file: serde_json::Value = serde_json::from_str(BUNDLED_CATALOG).expect("catalog json");
    let typed = bundled_catalog();
    assert!(typed.error.is_none(), "{:?}", typed.error);
    assert_eq!(
        serde_json::to_string(&typed).unwrap(),
        serde_json::to_string(&file).unwrap()
    );
}

/// A catalog that does not parse still answers the empty catalog with the
/// parse error, in the shape the untyped route served.
#[test]
fn a_broken_catalog_answers_the_empty_catalog_with_its_error() {
    let broken = super::Catalog {
        error: Some("boom".into()),
        plugins: Vec::new(),
        schema_version: 1,
        source: "first-party-bundled".into(),
    };
    let untyped = serde_json::json!({
        "schema_version": 1,
        "source": "first-party-bundled",
        "plugins": [],
        "error": "boom",
    });
    assert_eq!(
        serde_json::to_string(&broken).unwrap(),
        serde_json::to_string(&untyped).unwrap()
    );
}
