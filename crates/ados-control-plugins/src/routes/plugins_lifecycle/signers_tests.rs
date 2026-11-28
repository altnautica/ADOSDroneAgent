//! `GET /api/plugins/signers` through the real router.

use axum::http::StatusCode;
use base64::Engine as _;
use serde_json::Value;

use super::signers::spki_base64;
use super::tests::{fixture, get};

/// The compressed Ed25519 base point: a valid public key that is no
/// first-party signer.
const THIRD_PARTY_KEY: [u8; 32] = {
    let mut k = [0x66u8; 32];
    k[0] = 0x58;
    k
};

fn pem(raw: &[u8; 32]) -> String {
    format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
        spki_base64(raw)
    )
}

#[tokio::test]
async fn empty_store_lists_no_signers() {
    let f = fixture();
    let (status, body) = get(&f.state, "/api/plugins/signers").await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body, serde_json::json!({"signers": []}));
}

#[tokio::test]
async fn enrolled_key_is_listed_as_third_party() {
    let f = fixture();
    let keys = f.dir.path().join("plugin-keys");
    std::fs::create_dir_all(&keys).unwrap();
    std::fs::write(keys.join("example-fleet.pem"), pem(&THIRD_PARTY_KEY)).unwrap();
    // A file that is not a key is skipped, never fatal.
    std::fs::write(keys.join("broken.pem"), "not a key").unwrap();

    let (status, body) = get(&f.state, "/api/plugins/signers").await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    let signers = body["signers"].as_array().unwrap();
    assert_eq!(signers.len(), 1, "{body}");
    assert_eq!(signers[0]["signer_id"], "example-fleet");
    assert_eq!(signers[0]["first_party"], false);

    let der = base64::engine::general_purpose::STANDARD
        .decode(signers[0]["spki_base64"].as_str().unwrap())
        .unwrap();
    assert_eq!(der.len(), 44);
    assert_eq!(&der[12..], &THIRD_PARTY_KEY);
}

fn enrol(f: &super::tests::Fixture) {
    let keys = f.dir.path().join("plugin-keys");
    std::fs::create_dir_all(&keys).unwrap();
    std::fs::write(keys.join("example-fleet.pem"), pem(&THIRD_PARTY_KEY)).unwrap();
}

#[tokio::test]
async fn revoked_signer_is_not_listed() {
    let f = fixture();
    enrol(&f);
    std::fs::write(
        f.dir.path().join("plugin-revocations.json"),
        r#"{"signers": ["example-fleet"], "archives": []}"#,
    )
    .unwrap();
    let (status, body) = get(&f.state, "/api/plugins/signers").await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body, serde_json::json!({"signers": []}));
}

#[tokio::test]
async fn unreadable_revocation_list_refuses() {
    let f = fixture();
    enrol(&f);
    std::fs::write(f.dir.path().join("plugin-revocations.json"), "not json").unwrap();
    let (status, body) = get(&f.state, "/api/plugins/signers").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["kind"], "revocation_list_unreadable");
}
