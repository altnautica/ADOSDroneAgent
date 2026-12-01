//! The native plugin lifecycle through the real router, against a tempdir
//! plugin layout and a recording service backend.

use std::io::Write;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::util::ServiceExt;

use ados_plugin_host::archive::ARCHIVE_MAX_BYTES;
use ados_plugin_host::backend::RecordingBackend;
use ados_plugin_host::download::{
    DownloadBody, DownloadError, DownloadSource, StaticDownloadSource,
};
use ados_plugin_host::manifest::PluginManifest;
use ados_plugin_host::supervisor::{Paths, PluginSupervisor};

use super::install::BUILTIN_MANIFESTS;
use super::PluginLifecycle;
use ados_control_core::state::AppState;

const WEB_ID: &str = "com.example.web";

const WEB_MANIFEST: &str = "id: com.example.web\nversion: 1.0.0\nname: Web\nlicense: MIT\n\
compatibility:\n  ados_version: \">=0.1.0\"\n\
agent:\n  entrypoint: agent/py/x.py\n  permissions:\n    - event.publish\n    - mavlink.read\n\
gcs:\n  entrypoint: gcs/index.js\n  contributes:\n    panels:\n      - id: main\n";

pub(super) struct Fixture {
    pub(super) dir: tempfile::TempDir,
    pub(super) state: crate::routes::plugins_lifecycle::PluginsState,
    paths: Paths,
}

fn plugin_paths(root: &Path) -> Paths {
    Paths {
        install_dir: root.join("plugins"),
        unit_dir: root.join("units"),
        state_path: root.join("state").join("plugin-state.json"),
        log_dir: root.join("log"),
        control_dir: root.join("host"),
        loopback_guard_state: root.join("guard.json"),
        socket_dir: root.join("sockets"),
        token_secret: root.join("token-secret"),
        runner: root.join("runner"),
        run_dir: root.join("run"),
        data_root: root.join("plugin-data"),
        device_id_file: root.join("device-id"),
        clock_feed: None,
    }
}

/// A node of `profile` with the given `pairing.json` body.
fn fixture_with(
    profile: &'static str,
    pairing: &str,
    download: Option<Arc<dyn DownloadSource>>,
) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let paths = plugin_paths(root);
    let backend = Arc::new(RecordingBackend::default());
    let factory_paths = paths.clone();
    // The enrolled signer store and the revocation list live in the tempdir,
    // never the host's.
    let keys_dir = root.join("plugin-keys");
    let revocations = root.join("plugin-revocations.json");
    let lifecycle = PluginLifecycle::new(
        move || {
            PluginSupervisor::new(factory_paths.clone(), false, None, "1.0.0")
                .with_backend(backend.clone())
                .with_profile(profile)
                .with_trusted_keys_dir(keys_dir.clone())
                .with_revocations_path(revocations.clone())
        },
        download,
        paths.run_dir.clone(),
        paths.run_dir.clone(),
    )
    // Delivery resolves every declared model as cached, so a test sees what
    // enable recorded without a network.
    .with_model_delivery(Arc::new(|entries: Vec<Value>| {
        Box::pin(async move {
            entries
                .iter()
                .map(|e| json!({"state": "resolved", "model_id": e["id"]}))
                .collect()
        })
    }));

    let config = root.join("config.yaml");
    std::fs::write(
        &config,
        format!("agent:\n  device_id: node-7\n  profile: {profile}\n"),
    )
    .unwrap();
    let pairing_json = root.join("pairing.json");
    std::fs::write(&pairing_json, pairing).unwrap();
    let pairing_paths = ados_control_core::state::PairingPaths {
        config,
        pairing_json: pairing_json.clone(),
        wfb_key_dir: root.join("wfb"),
        bind_state: root.join("bind-state.json"),
        profile_conf: root.join("profile.conf"),
        mesh_role: root.join("mesh-role"),
        relay_secret: root.join("relay-peer-secret"),
    };
    let state = AppState::new(
        Arc::new(ados_control_core::auth::PairingState::with_path(
            pairing_json,
        )),
        ados_control_core::ipc::StateIpcClient::disconnected(),
        ados_control_core::ipc::MavlinkIpcClient::new(root.join("mavlink.sock")),
        ados_control_core::ipc::LogdQueryClient::new(root.join("logd-query.sock")),
        root.join("board.json"),
        pairing_paths,
        Arc::new(ados_control_core::dashboard_pin::DashboardPin::with_path(
            root.join("dashboard-pin.json"),
        )),
        Arc::new(ados_control_core::mcp::McpTokenStore::with_path(
            root.join("mcp-token.json"),
        )),
    );
    let state = crate::routes::plugins_lifecycle::PluginsState {
        app: state,
        plugins: lifecycle,
    };
    Fixture { dir, state, paths }
}

pub(super) fn fixture() -> Fixture {
    fixture_with("drone", r#"{"paired": false}"#, None)
}

/// A stored (uncompressed) `.adosplug` with the given entries.
fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in entries {
            zip.start_file(*name, stored).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }
    buf
}

fn web_archive() -> Vec<u8> {
    archive(&[
        ("manifest.yaml", WEB_MANIFEST.as_bytes()),
        ("gcs/index.js", b"export default 1;"),
    ])
}

fn multipart(file_name: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    let boundary = "ados-test-boundary";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

async fn send(
    state: &crate::routes::plugins_lifecycle::PluginsState,
    request: Request<Body>,
) -> (StatusCode, Vec<u8>) {
    let router = crate::register::test_router(state.clone());
    let resp = router.oneshot(request).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, body)
}

pub(super) async fn get(
    state: &crate::routes::plugins_lifecycle::PluginsState,
    uri: &str,
) -> (StatusCode, Vec<u8>) {
    send(
        state,
        Request::builder().uri(uri).body(Body::empty()).unwrap(),
    )
    .await
}

async fn post_json(
    state: &crate::routes::plugins_lifecycle::PluginsState,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
    let (status, bytes) = send(
        state,
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await;
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn upload(
    state: &crate::routes::plugins_lifecycle::PluginsState,
    uri: &str,
    bytes: &[u8],
) -> (StatusCode, Value) {
    let (content_type, body) = multipart("web.adosplug", bytes);
    let (status, bytes) = send(
        state,
        Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", content_type)
            .body(Body::from(body))
            .unwrap(),
    )
    .await;
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn envelope(body: &Value) -> (u64, &str) {
    assert_eq!(body["ok"], json!(false), "{body}");
    (
        body["code"].as_u64().unwrap(),
        body["kind"].as_str().unwrap(),
    )
}

async fn install_web(f: &Fixture) -> Value {
    let (status, body) = upload(
        &f.state,
        "/api/plugins/install?requested_permissions=event.publish,mavlink.read",
        &web_archive(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn read_job(f: &Fixture, job: &str) -> Value {
    let path = f.paths.run_dir.join(format!("plugin_install_{job}.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[tokio::test]
async fn not_found_is_the_client_envelope_byte_for_byte() {
    let f = fixture();
    let (status, body) = get(&f.state, "/api/plugins/com.example.none").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        r#"{"ok":false,"code":14,"kind":"not_found","detail":"plugin com.example.none not installed"}"#
    );
    // A lifecycle write on a missing plugin is the same refusal, not a 500.
    let (status, body) =
        post_json(&f.state, "/api/plugins/com.example.none/enable", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(envelope(&body), (14, "not_found"));
}

#[tokio::test]
async fn a_malformed_signature_is_code_10() {
    let f = fixture();
    let bad = archive(&[
        ("manifest.yaml", WEB_MANIFEST.as_bytes()),
        ("gcs/index.js", b"x"),
        ("SIGNATURE", b"only-one-line\n"),
    ]);
    for route in ["/api/plugins/parse", "/api/plugins/install"] {
        let (status, body) = upload(&f.state, route, &bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{route}");
        assert_eq!(envelope(&body), (10, "signature_invalid"), "{route}");
    }
}

#[tokio::test]
async fn install_grants_the_requested_permissions_and_refuses_an_undeclared_one() {
    let f = fixture();
    let body = install_web(&f).await;
    assert_eq!(body["plugin_id"], json!(WEB_ID));
    assert_eq!(body["granted"], json!(["event.publish", "mavlink.read"]));
    assert_eq!(body["job_id"], Value::Null);

    let (status, body) = post_json(
        &f.state,
        "/api/plugins/com.example.web/grant",
        json!({"permission_id": "mavlink.write"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(envelope(&body), (11, "permission_deny"));

    // The detail read carries the grant set and the GCS block the GCS mounts from.
    let (status, detail) = get(&f.state, "/api/plugins/com.example.web").await;
    assert_eq!(status, StatusCode::OK);
    let detail: Value = serde_json::from_slice(&detail).unwrap();
    assert_eq!(
        detail["granted_capabilities"],
        json!(["event.publish", "mavlink.read"])
    );
    assert_eq!(detail["manifest"]["gcs"]["isolation"], json!("iframe"));
    assert_eq!(detail["manifest"]["license"], json!("MIT"));
    assert_eq!(detail["manifest"]["halves"], json!(["agent", "gcs"]));
    assert_eq!(
        detail["manifest"]["permissions"][0]["label"],
        json!("Publish events on the plugin event bus")
    );

    // Revoke answers what is still granted.
    let (status, bytes) = send(
        &f.state,
        Request::builder()
            .method("DELETE")
            .uri("/api/plugins/com.example.web/perms/mavlink.read")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let revoked: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(revoked["granted"], json!(["event.publish"]));
}

/// A download body the source reports as larger than the archive cap.
struct Oversized;

impl DownloadSource for Oversized {
    fn open(&self, _url: &str) -> Result<DownloadBody, DownloadError> {
        Ok(DownloadBody {
            reader: Box::new(std::io::empty()),
            content_length: Some(ARCHIVE_MAX_BYTES + 1),
        })
    }
}

#[tokio::test]
async fn an_oversized_download_is_archive_too_large() {
    let f = fixture_with("drone", r#"{"paired": false}"#, Some(Arc::new(Oversized)));
    let url = "https://github.com/example/web/releases/download/v1/web.adosplug";
    let (status, body) = post_json(
        &f.state,
        "/api/plugins/parse_from_url",
        json!({ "url": url }),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(envelope(&body), (13, "archive_too_large"));
    // A host off the allowlist never reaches the transport.
    let (status, body) = post_json(
        &f.state,
        "/api/plugins/parse_from_url",
        json!({ "url": "https://example.com/web.adosplug" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(envelope(&body), (2, "url_invalid"));
}

#[tokio::test]
async fn a_target_profile_refusal_is_code_18_and_fails_the_job() {
    let f = fixture();
    let manifest = "id: com.example.ws\nversion: 1.0.0\nname: Ws\ncompatibility:\n  \
                    ados_version: \">=0.1.0\"\nagent:\n  entrypoint: agent/py/x.py\n  \
                    target_profiles: [workstation]\n";
    let (status, body) = upload(
        &f.state,
        "/api/plugins/install?job_id=job-1",
        &archive(&[("manifest.yaml", manifest.as_bytes())]),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(envelope(&body), (18, "incompatible"));
    assert_eq!(
        body["detail"],
        json!("incompatible: target_profiles excludes drone")
    );
    let job = read_job(&f, "job-1");
    assert_eq!(job["stage"], json!("failed"));
    assert_eq!(job["kind"], json!("incompatible"));
    assert_eq!(job["jobId"], json!("job-1"));
}

#[tokio::test]
async fn url_install_walks_the_job_and_reports_the_archive_digest() {
    let url = "https://github.com/example/web/releases/download/v1/web.adosplug";
    let bytes = web_archive();
    let sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    let source = StaticDownloadSource::default().with(url, bytes);
    let f = fixture_with("drone", r#"{"paired": false}"#, Some(Arc::new(source)));

    let (status, body) = post_json(
        &f.state,
        "/api/plugins/install_from_url",
        json!({"url": url, "expected_sha256": "00".repeat(32), "job_id": "j2"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(envelope(&body), (12, "sha256_mismatch"));
    assert_eq!(read_job(&f, "j2")["stage"], json!("failed"));

    let (status, body) = post_json(
        &f.state,
        "/api/plugins/install_from_url",
        json!({"url": url, "expected_sha256": sha, "job_id": "j3",
               "requested_permissions": ["event.publish"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sha256"], json!(sha));
    assert_eq!(body["granted"], json!(["event.publish"]));
    let job = read_job(&f, "j3");
    assert_eq!(job["stage"], json!("completed"));
    assert_eq!(job["pluginId"], json!(WEB_ID));
}

#[tokio::test]
async fn a_catalog_install_must_pin_the_catalog_digest() {
    let f = fixture();
    let catalog = super::read::bundled_catalog();
    let url = catalog.plugins[0].download_url.as_str();
    let (status, body) = post_json(
        &f.state,
        "/api/plugins/install_from_url",
        json!({"url": url, "from_catalog": true}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(envelope(&body), (2, "sha256_required"));
    let (status, body) = post_json(
        &f.state,
        "/api/plugins/install_from_url",
        json!({"url": url, "from_catalog": true, "expected_sha256": "ab".repeat(32)}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(envelope(&body), (12, "catalog_mismatch"));
}

#[tokio::test]
async fn a_catalog_install_naming_an_uncatalogued_url_is_refused() {
    let f = fixture();
    let (status, body) = post_json(
        &f.state,
        "/api/plugins/install_from_url",
        json!({"url": "https://github.com/example/web/releases/download/v1/web.adosplug",
               "from_catalog": true, "expected_sha256": "ab".repeat(32), "job_id": "cat-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(envelope(&body), (12, "catalog_mismatch"));
    assert_eq!(read_job(&f, "cat-1")["stage"], json!("failed"));
}

#[tokio::test]
async fn every_refusal_fails_the_job_and_a_mangled_job_id_is_refused() {
    let f = fixture();
    // Refused before any download: the job still ends `failed`.
    let (status, _) = post_json(
        &f.state,
        "/api/plugins/install_from_url",
        json!({"url": "https://example.com/web.adosplug", "job_id": "early-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let job = read_job(&f, "early-1");
    assert_eq!(job["stage"], json!("failed"));
    assert_eq!(job["kind"], json!("url_invalid"));
    // A malformed upload fails its job too.
    let (content_type, body) = multipart("web.zip", b"x");
    let (status, _) = send(
        &f.state,
        Request::builder()
            .method("POST")
            .uri("/api/plugins/install?job_id=early-2")
            .header("content-type", content_type)
            .body(Body::from(body))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(read_job(&f, "early-2")["stage"], json!("failed"));
    // An id that would change under sanitising is refused, not merged with
    // another job's file.
    let (status, body) = post_json(
        &f.state,
        "/api/plugins/install_from_url",
        json!({"url": "https://example.com/web.adosplug", "job_id": "a/b"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(envelope(&body).1, "usage_error");
    assert!(!f.paths.run_dir.join("plugin_install_ab.json").exists());
}

#[tokio::test]
async fn the_catalog_is_served_natively() {
    let f = fixture();
    let (status, body) = get(&f.state, "/api/v1/plugins/catalog").await;
    assert_eq!(status, StatusCode::OK);
    let served: Value = serde_json::from_slice(&body).unwrap();
    let bundled: Value = serde_json::from_str(include_str!(
        "../../../../../src/ados/data/plugin-catalog.json"
    ))
    .unwrap();
    assert_eq!(served, bundled);
}

#[tokio::test]
async fn gcs_assets_manifest_and_attestation_are_served_from_the_install() {
    let f = fixture();
    install_web(&f).await;

    let (status, body) = get(&f.state, "/api/plugins/com.example.web/gcs/index.js").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"export default 1;");
    let (status, body) = get(
        &f.state,
        "/api/plugins/com.example.web/gcs/..%2f..%2fstate%2fplugin-state.json",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(envelope(&body), (12, "manifest_invalid"));
    let (status, _) = get(&f.state, "/api/plugins/com.example.web/gcs/missing.js").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = get(&f.state, "/api/plugins/com.example.web/manifest").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, WEB_MANIFEST.as_bytes());

    let (status, body) = get(&f.state, "/api/plugins/com.example.web/attestation").await;
    assert_eq!(status, StatusCode::OK);
    let att: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(att["signature"], Value::Null);
    let manifest_sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(WEB_MANIFEST));
    assert!(att["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["path"] == json!("manifest.yaml") && e["sha256"] == json!(manifest_sha)));
}

#[tokio::test]
async fn the_locale_bundle_is_served_and_a_bad_tag_is_refused() {
    let f = fixture();
    install_web(&f).await;
    let locales = f.paths.install_dir.join(WEB_ID).join("locales");
    std::fs::create_dir_all(&locales).unwrap();
    std::fs::write(locales.join("en.json"), br#"{"settings.title":"Settings"}"#).unwrap();

    let (status, body) = get(&f.state, "/api/plugins/com.example.web/locales/en").await;
    assert_eq!(status, StatusCode::OK);
    let bundle: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(bundle["settings.title"], json!("Settings"));

    let (status, _) = get(&f.state, "/api/plugins/com.example.web/locales/de").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = get(
        &f.state,
        "/api/plugins/com.example.web/locales/..%2fmanifest",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(envelope(&body), (12, "manifest_invalid"));
    let (status, _) = get(&f.state, "/api/plugins/com.example.missing/locales/en").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_capability_token_needs_a_pairing_and_carries_the_grants() {
    let f = fixture();
    install_web(&f).await;
    let (status, body) = post_json(
        &f.state,
        "/api/plugins/capability-token",
        json!({"plugin_id": WEB_ID}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(envelope(&body), (11, "not_paired"));

    let paired = fixture_with(
        "drone",
        r#"{"paired": true, "api_key": "ados_test_pairing_key"}"#,
        None,
    );
    install_web(&paired).await;
    let (status, body) = post_json(
        &paired.state,
        "/api/plugins/capability-token",
        json!({"plugin_id": WEB_ID, "operator_id": "op"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["issuer"], json!("agent:node-7"));
    assert_eq!(
        body["grantedCapabilities"],
        json!(["event.publish", "mavlink.read"])
    );
    let expected = super::token::mint_token(
        "ados_test_pairing_key",
        WEB_ID,
        "node-7",
        "op",
        &["event.publish".to_string(), "mavlink.read".to_string()],
        body["expiresAt"].as_i64().unwrap(),
    );
    assert_eq!(body["token"], json!(expected));
}

#[test]
fn every_builtin_manifest_parses() {
    for (id, yaml) in BUILTIN_MANIFESTS {
        let manifest = PluginManifest::from_yaml_text(yaml).unwrap();
        assert_eq!(manifest.id, id);
    }
}

#[tokio::test]
async fn a_builtin_installs_unsigned_from_the_agent_package() {
    let f = fixture();
    let (status, body) = post_json(
        &f.state,
        "/api/plugins/install_builtin",
        json!({"plugin_id": "io.altnautica.geofence"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["signer_id"], Value::Null);
    let (_, list) = get(&f.state, "/api/plugins").await;
    let list: Value = serde_json::from_slice(&list).unwrap();
    assert_eq!(
        list["installs"][0]["source_uri"],
        json!("builtin:io.altnautica.geofence")
    );
    let (status, body) = post_json(
        &f.state,
        "/api/plugins/install_builtin",
        json!({"plugin_id": "io.altnautica.nope"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(envelope(&body), (14, "not_found"));
}

#[cfg(unix)]
/// Answer one HTTP request on a Unix socket with `response`, handing back the
/// request head it read.
fn serve_once_unix(path: &Path, response: Vec<u8>) -> tokio::task::JoinHandle<String> {
    let listener = tokio::net::UnixListener::bind(path).unwrap();
    tokio::spawn(async move {
        let (mut conn, _) = listener.accept().await.unwrap();
        let head = read_head(&mut conn).await;
        conn.write_all(&response).await.unwrap();
        conn.flush().await.unwrap();
        head
    })
}

/// Read up to the end of an HTTP head.
async fn read_head<S: tokio::io::AsyncRead + Unpin>(conn: &mut S) -> String {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if conn.read(&mut byte).await.unwrap() == 0 {
            break;
        }
        head.push(byte[0]);
    }
    String::from_utf8(head).unwrap()
}

/// `WEB_MANIFEST` with one by-reference model and one entry that is not one.
fn vision_archive() -> Vec<u8> {
    let manifest = WEB_MANIFEST.replace(
        "    - mavlink.read\n",
        "    - mavlink.read\n  contributes:\n    vision:\n      models:\n\
         \x20       - id: m1\n          runtime: onnx\n        - id: bare\n",
    );
    archive(&[
        ("manifest.yaml", manifest.as_bytes()),
        ("gcs/index.js", b"export default 1;"),
    ])
}

#[tokio::test]
async fn enable_records_the_delivered_models_and_the_route_reports_them() {
    let f = fixture();
    let (status, body) = upload(
        &f.state,
        "/api/plugins/install?requested_permissions=event.publish,mavlink.read",
        &vision_archive(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) =
        post_json(&f.state, "/api/plugins/com.example.web/enable", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let installs = ados_plugin_host::state::load_state(Some(&f.paths.state_path));
    let delivered = json!([
        {"state": "resolved", "model_id": "m1"},
        {"state": "resolved", "model_id": "bare"},
    ]);
    assert_eq!(installs[0].model_status, Some(delivered.clone()));

    let (status, body) = post_json(
        &f.state,
        "/api/vision/plugin-models/com.example.web/deliver",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["models"], delivered);
    let (status, body) = post_json(
        &f.state,
        "/api/vision/plugin-models/com.example.none/deliver",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(envelope(&body), (14, "not_found"));
}

#[tokio::test]
async fn a_plugin_declaring_no_models_records_none() {
    let f = fixture();
    install_web(&f).await;
    let (status, body) =
        post_json(&f.state, "/api/plugins/com.example.web/enable", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let installs = ados_plugin_host::state::load_state(Some(&f.paths.state_path));
    assert_eq!(installs[0].model_status, None);
}

#[cfg(unix)]
fn http_socket(f: &Fixture) -> PathBuf {
    let dir = f.paths.run_dir.join("plugin-http").join(WEB_ID);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("http.sock")
}

#[tokio::test]
async fn the_passthrough_is_503_without_a_plugin_socket() {
    let f = fixture();
    let (status, body) = get(&f.state, "/api/plugins/com.example.web/x/status").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        String::from_utf8(body).unwrap(),
        r#"{"detail":"plugin com.example.web is not serving HTTP"}"#
    );
}

#[cfg(unix)]
#[tokio::test]
async fn the_passthrough_rewrites_the_path_and_drops_the_operator_key() {
    let f = fixture();
    let upstream = serve_once_unix(
        &http_socket(&f),
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi".to_vec(),
    );
    let (status, body) = send(
        &f.state,
        Request::builder()
            .uri("/api/plugins/com.example.web/x/jobs/a%20b?since=5")
            .header("x-ados-key", "secret")
            .header("x-plugin-header", "kept")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"hi");
    let head = upstream.await.unwrap().to_ascii_lowercase();
    assert!(
        head.starts_with("get /jobs/a%20b?since=5 http/1.1\r\n"),
        "{head}"
    );
    assert!(head.contains("x-plugin-header: kept"));
    assert!(!head.contains("x-ados-key"), "{head}");
}

/// Serve the router on loopback TCP, so a WebSocket upgrade runs end to end.
async fn serve_tcp(state: &crate::routes::plugins_lifecycle::PluginsState) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = crate::register::test_router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    addr
}

fn ws_handshake(path: &str, protocols: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: node\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Protocol: {protocols}\r\n\r\n"
    )
}

/// Read one unmasked server frame: `(opcode, payload)`.
async fn read_frame(conn: &mut tokio::net::TcpStream) -> (u8, Vec<u8>) {
    let mut hdr = [0u8; 2];
    conn.read_exact(&mut hdr).await.unwrap();
    let mut len = u64::from(hdr[1] & 0x7f);
    if len == 126 {
        let mut ext = [0u8; 2];
        conn.read_exact(&mut ext).await.unwrap();
        len = u64::from(u16::from_be_bytes(ext));
    }
    let mut payload = vec![0u8; len as usize];
    conn.read_exact(&mut payload).await.unwrap();
    (hdr[0] & 0x0f, payload)
}

#[cfg(unix)]
#[tokio::test]
async fn a_passthrough_websocket_pipes_both_ways_and_answers_the_ticket_protocol() {
    let f = fixture();
    let listener = tokio::net::UnixListener::bind(http_socket(&f)).unwrap();
    let upstream = tokio::spawn(async move {
        let (mut conn, _) = listener.accept().await.unwrap();
        let head = read_head(&mut conn).await;
        conn.write_all(
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
              Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n",
        )
        .await
        .unwrap();
        conn.write_all(b"\x81\x05hello").await.unwrap();
        let mut from_client = [0u8; 4];
        conn.read_exact(&mut from_client).await.unwrap();
        (head, from_client)
    });
    let addr = serve_tcp(&f.state).await;
    let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
    conn.write_all(
        ws_handshake(
            "/api/plugins/com.example.web/x/live?a=1",
            "ados-ws-ticket, v1|plugins.http:com.example.web|1|2|ff",
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let response = read_head(&mut conn).await.to_ascii_lowercase();
    assert!(response.starts_with("http/1.1 101"), "{response}");
    assert!(
        response.contains("sec-websocket-protocol: ados-ws-ticket"),
        "{response}"
    );
    assert_eq!(read_frame(&mut conn).await, (0x1, b"hello".to_vec()));
    conn.write_all(b"ping").await.unwrap();
    let (head, from_client) = upstream.await.unwrap();
    let head = head.to_ascii_lowercase();
    assert!(head.starts_with("get /live?a=1 http/1.1\r\n"), "{head}");
    assert!(
        !head.contains("sec-websocket-protocol"),
        "the ticket leaked: {head}"
    );
    assert_eq!(&from_client, b"ping");
}

#[tokio::test]
async fn the_job_stream_sends_the_stage_and_closes_on_a_terminal_one() {
    let f = fixture();
    std::fs::create_dir_all(&f.paths.run_dir).unwrap();
    std::fs::write(
        f.paths.run_dir.join("plugin_install_job-9.json"),
        r#"{"jobId":"job-9","pluginId":"com.example.web","stage":"completed","updatedAt":1}"#,
    )
    .unwrap();
    let addr = serve_tcp(&f.state).await;
    let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
    conn.write_all(
        ws_handshake("/api/plugins/jobs/job-9", "ados-ws-ticket, v1|x|1|2|ff").as_bytes(),
    )
    .await
    .unwrap();
    let response = read_head(&mut conn).await.to_ascii_lowercase();
    assert!(response.starts_with("http/1.1 101"), "{response}");
    assert!(response.contains("sec-websocket-protocol: ados-ws-ticket"));
    let (opcode, payload) = read_frame(&mut conn).await;
    assert_eq!(opcode, 0x1);
    let stage: Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(stage["stage"], json!("completed"));
    assert_eq!(stage["pluginId"], json!(WEB_ID));
    let (opcode, _) = read_frame(&mut conn).await;
    assert_eq!(opcode, 0x8, "a terminal stage closes the stream");
    // The delivered record is gone, so a job reusing the id starts clean.
    assert!(!f.paths.run_dir.join("plugin_install_job-9.json").exists());
}

#[tokio::test]
async fn pin_and_auto_update_persist_on_the_install() {
    let f = fixture();
    install_web(&f).await;
    let (status, body) = post_json(
        &f.state,
        "/api/plugins/com.example.web/pin",
        json!({"version": "1.0.0"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["pinned_version"], json!("1.0.0"));
    let (status, _) = post_json(
        &f.state,
        "/api/plugins/com.example.web/auto-update",
        json!({"enabled": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let installs = ados_plugin_host::state::load_state(Some(&f.paths.state_path));
    assert_eq!(installs[0].pinned_version.as_deref(), Some("1.0.0"));
    assert!(!installs[0].auto_update);
    let (status, body) =
        post_json(&f.state, "/api/plugins/com.example.none/unpin", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(envelope(&body), (14, "not_found"));
}

#[tokio::test]
async fn plugin_detail_includes_unit_and_log_paths() {
    let f = fixture();
    let manifest = "id: com.example.rustplug\nversion: 1.0.0\nname: Rust Plug\nlicense: MIT\n\
compatibility:\n  ados_version: \">=0.1.0\"\n\
agent:\n  entrypoint: agent/bin/com.example.rustplug\n  runtime: rust\n  permissions:\n    - event.publish\n\
  \x20 contributes:\n    services:\n      - name: helper\n        command: agent/bin/helper\n";
    let bytes = archive(&[
        ("manifest.yaml", manifest.as_bytes()),
        ("agent/bin/com.example.rustplug", b"\x7fELF"),
        ("agent/bin/helper", b"\x7fELF"),
    ]);
    let (status, body) = upload(
        &f.state,
        "/api/plugins/install?requested_permissions=event.publish",
        &bytes,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = get(&f.state, "/api/plugins/com.example.rustplug").await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        body["unit"],
        json!("ados-plugin-com-example-rustplug-3bb2d8d0.service")
    );
    let log_dir = f.paths.log_dir.clone();
    assert_eq!(
        body["log_path"],
        json!(log_dir
            .join("com-example-rustplug-3bb2d8d0.log")
            .to_string_lossy())
    );
    assert_eq!(
        body["service_logs"]["helper"],
        json!(log_dir
            .join("com-example-rustplug-3bb2d8d0-helper.log")
            .to_string_lossy())
    );
    assert_eq!(body["install"]["revocation_pending"], json!(false));
}

#[tokio::test]
async fn list_and_detail_carry_the_failure_reason() {
    let f = fixture();
    let (status, body) = upload(
        &f.state,
        "/api/plugins/install?requested_permissions=event.publish",
        &web_archive(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // A healthy install reads `failure_reason: null` on both reads.
    let (_, list) = get(&f.state, "/api/plugins").await;
    let list: Value = serde_json::from_slice(&list).unwrap();
    assert_eq!(list["installs"][0]["failure_reason"], Value::Null);
    assert!(list["installs"][0]
        .as_object()
        .unwrap()
        .contains_key("failure_reason"));

    // The host records a tamper stop on the install; both reads expose it.
    let state_path = f.paths.state_path.clone();
    let mut installs = ados_plugin_host::state::load_state(Some(&state_path));
    installs[0].status = ados_plugin_host::state::PluginStatus::Failed;
    installs[0].failure_reason = Some("tampered: agent/py/x.py digest mismatch".to_string());
    ados_plugin_host::state::save_state(&installs, Some(&state_path)).unwrap();

    let (_, list) = get(&f.state, "/api/plugins").await;
    let list: Value = serde_json::from_slice(&list).unwrap();
    assert_eq!(list["installs"][0]["status"], json!("failed"));
    assert_eq!(
        list["installs"][0]["failure_reason"],
        json!("tampered: agent/py/x.py digest mismatch")
    );
    let (status, detail) = get(&f.state, &format!("/api/plugins/{WEB_ID}")).await;
    assert_eq!(status, StatusCode::OK);
    let detail: Value = serde_json::from_slice(&detail).unwrap();
    assert_eq!(
        detail["install"]["failure_reason"],
        json!("tampered: agent/py/x.py digest mismatch")
    );
}

async fn delete(
    state: &crate::routes::plugins_lifecycle::PluginsState,
    uri: &str,
) -> (StatusCode, Value) {
    let (status, bytes) = send(
        state,
        Request::builder()
            .method("DELETE")
            .uri(uri)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn remove_answers_a_warning_only_when_the_manifest_was_unreadable() {
    let f = fixture();
    install_web(&f).await;
    let (status, body) = delete(&f.state, "/api/plugins/com.example.web").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"ok": true, "warning": null}));

    // A tampered manifest no longer blocks the remove; the reason comes back.
    install_web(&f).await;
    std::fs::write(
        f.paths.install_dir.join(WEB_ID).join("manifest.yaml"),
        "id: tampered\n",
    )
    .unwrap();
    let (status, body) = delete(&f.state, "/api/plugins/com.example.web").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], json!(true));
    assert!(
        body["warning"]
            .as_str()
            .is_some_and(|w| w.contains("manifest hash mismatch")),
        "{body}"
    );
    let (status, _) = get(&f.state, "/api/plugins/com.example.web").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[test]
fn board_and_revocation_refusals_carry_their_own_kind() {
    use ados_plugin_host::errors::{
        LifecycleError, SignatureError, SignatureErrorKind, SupervisorError,
    };
    let board = LifecycleError::from(SupervisorError(
        "refused: board_mismatch: plugin com.example.x does not support board rpi4b".into(),
    ));
    let r = super::Refusal::from_install(board);
    assert_eq!((r.code, r.kind.as_str()), (18, "board_mismatch"));
    let unreadable = LifecycleError::from(SignatureError::new(
        SignatureErrorKind::Revoked,
        "refused: revocation_list_unreadable: revocation list is not JSON",
    ));
    let r = super::Refusal::from_install(unreadable);
    assert_eq!(
        (r.code, r.kind.as_str()),
        (19, "revocation_list_unreadable")
    );
    let revoked = LifecycleError::from(SupervisorError(
        "refused: signer_revoked: plugin com.example.x may not be enabled".into(),
    ));
    let r = super::Refusal::from_operation(&revoked);
    assert_eq!((r.code, r.kind.as_str()), (19, "refused"));
}
