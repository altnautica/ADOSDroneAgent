use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};

use super::*;

fn model(variants: Value) -> ModelInfo {
    ModelInfo::from_registry(&json!({"id": "yolo", "task": "detection", "variants": variants}))
}

fn env_in(dir: &Path) -> ModelEnv {
    ModelEnv {
        models_dir: dir.to_path_buf(),
        registry_url: String::new(),
        cache_max_mb: 500,
        backend: "auto".into(),
        npu_tops: 0.0,
        has_hailo: false,
        board: None,
        board_hint: None,
        auth_path: dir.join("auth.json"),
    }
}

/// Serve `router` on loopback; the base URL.
async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

fn sha(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

async fn wait_done(m: &ModelManager, id: &str) -> DownloadProgress {
    for _ in 0..200 {
        let p = m.progress(id);
        if matches!(p.state, DownloadState::Completed | DownloadState::Failed) {
            return p;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("download of {id} never finished");
}

#[test]
fn the_runtime_order_picks_the_variant_before_the_tops() {
    let m = model(json!([
        {"runtime": "onnx", "min_tops": 0, "filename": "a.onnx"},
        {"runtime": "rknn", "min_tops": 2, "filename": "small.rknn"},
        {"runtime": "rknn", "min_tops": 6, "filename": "big.rknn"},
    ]));
    let npu = available_runtimes("auto", Some("rk3588"), false).unwrap();
    let pick = select_variant(&m, Some(&npu), None, 6.0).unwrap();
    assert_eq!(
        pick["filename"], "big.rknn",
        "the most demanding variant that fits"
    );
    let pick = select_variant(&m, Some(&npu), None, 1.0).unwrap();
    assert_eq!(
        pick["filename"], "small.rknn",
        "none fits: the least demanding"
    );
    let cpu = available_runtimes("auto", None, false).unwrap();
    assert_eq!(
        select_variant(&m, Some(&cpu), None, 0.0).unwrap()["filename"],
        "a.onnx"
    );
    assert!(select_variant(&model(json!([{"runtime": "hailo"}])), Some(&cpu), None, 0.0).is_none());
}

#[test]
fn an_rknn_variant_loads_only_on_its_platform() {
    let m = model(json!([
        {"runtime": "rknn", "platform": "rk3576", "filename": "a.rknn"},
        {"runtime": "rknn", "platform": "RK3588", "filename": "b.rknn"},
    ]));
    let platform = ados_config::vision::rknn_platform("Radxa ROCK 5C Lite (RK3582)");
    assert_eq!(platform, Some("rk3588"));
    let rt = available_runtimes("auto", platform, false).unwrap();
    assert_eq!(
        select_variant(&m, Some(&rt), platform, 0.0).unwrap()["filename"],
        "b.rknn"
    );
    assert!(select_variant(&m, Some(&["rknn"]), None, 0.0).is_none());
}

#[test]
fn boards_map_to_their_model_family() {
    assert_eq!(board_family(Some("Orange Pi 5 Plus")), "rk3588");
    assert_eq!(board_family(Some("Jetson Orin Nano")), "orin");
    assert_eq!(board_family(Some("Raspberry Pi CM5")), "raspberrypi-5");
    assert_eq!(board_family(Some("cubie-a7s")), "cpu");
    assert_eq!(board_family(Some("rpi4b")), "generic");
    assert_eq!(board_family(None), "generic");
}

#[test]
fn progress_serializes_rounded() {
    let p = DownloadProgress {
        state: DownloadState::Downloading,
        bytes_downloaded: 1,
        total_bytes: 3,
        speed_bps: 2.5,
        eta_seconds: 3.5,
        error: None,
    };
    assert_eq!(
        serde_json::to_string(&p.to_wire()).unwrap(),
        json!({"state": "downloading", "percent": 33.3, "bytes_downloaded": 1,
               "total_bytes": 3, "speed_bps": 2, "eta_seconds": 4, "error": null})
        .to_string()
    );
    assert_eq!(
        DownloadProgress::default().to_wire().state,
        DownloadState::Idle
    );
}

#[test]
fn the_installed_list_merges_the_catalog_and_names_registry_tasks() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(CUSTOM_CATALOG),
        json!([{"id": "mine", "classes": ["cat"]}, {"name": "no id"}]).to_string(),
    )
    .unwrap();
    std::fs::write(dir.path().join("mine.onnx"), b"xx").unwrap();
    std::fs::write(dir.path().join("depth.onnx"), b"xyz").unwrap();
    std::fs::write(dir.path().join("loose.rknn"), b"y").unwrap();
    std::fs::write(dir.path().join("notes.txt"), b"z").unwrap();
    std::fs::write(dir.path().join("pod.hef"), b"1234").unwrap();
    let registry = vec![ModelInfo::from_registry(&json!({
        "id": "midas", "task": "depth", "variants": [{"filename": "depth.onnx"}]
    }))];
    let listed = list_installed(dir.path(), &registry);
    assert_eq!(
        listed,
        vec![
            json!({"id": "mine", "classes": ["cat"], "custom": true}),
            json!({"id": "depth", "filename": "depth.onnx", "size_bytes": 3,
                   "format": "onnx", "task": "depth", "registry_id": "midas"}),
            json!({"id": "loose", "filename": "loose.rknn", "size_bytes": 1, "format": "rknn"}),
            json!({"id": "pod", "filename": "pod.hef", "size_bytes": 4, "format": "hef"}),
        ]
    );
    let usage = cache_usage(dir.path(), 1);
    assert_eq!(usage.used_bytes, 10, "the model files only");
    assert_eq!(usage.max_bytes, 1024 * 1024);
    assert!(list_installed(&dir.path().join("absent"), &registry).is_empty());
}

#[test]
fn the_models_dir_follows_the_config() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(&cfg, "vision:\n  models_dir: /var/ados/custom-models\n").unwrap();
    assert_eq!(
        configured_models_dir(&cfg),
        Some(PathBuf::from("/var/ados/custom-models"))
    );
    assert_eq!(
        models_dir_at(&cfg),
        PathBuf::from("/var/ados/custom-models")
    );
    std::fs::write(&cfg, "vision:\n  models_dir: \"\"\n").unwrap();
    assert_eq!(
        configured_models_dir(&cfg),
        None,
        "a blank dir falls through"
    );
    std::fs::write(&cfg, "system:\n  models_dir: /x\n").unwrap();
    assert_eq!(
        configured_models_dir(&cfg),
        None,
        "the key lives under vision"
    );
    assert_eq!(
        configured_models_dir(Path::new("/nonexistent/config.yaml")),
        None
    );
}

#[test]
fn the_env_reads_the_board_sidecar_and_vision_config() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(
        &cfg,
        "vision:\n  backend: rknn\n  models_cache_max_mb: 64\n",
    )
    .unwrap();
    let board = dir.path().join("board.json");
    std::fs::write(
        &board,
        json!({"name": "Radxa ROCK 5C", "soc": "RK3582", "model": "rock-5c", "npu_tops": 6})
            .to_string(),
    )
    .unwrap();
    let env = ModelEnv::load(&cfg, &board, dir.path());
    assert_eq!(env.backend, "rknn");
    assert_eq!(env.cache_max_mb, 64);
    assert_eq!(env.npu_tops, 6.0);
    assert_eq!(env.board.as_deref(), Some("RK3582"));
    assert_eq!(
        env.board_hint.as_deref(),
        Some("Radxa ROCK 5C RK3582 rock-5c")
    );
    assert_eq!(env.platform(), Some("rk3588"));
    assert_eq!(env.registry_url, DEFAULT_REGISTRY_URL);
    let bare = ModelEnv::load(
        &dir.path().join("none"),
        &dir.path().join("none"),
        dir.path(),
    );
    assert_eq!(
        (bare.backend.as_str(), bare.npu_tops, bare.board),
        ("auto", 0.0, None)
    );
}

#[tokio::test]
async fn the_registry_revalidates_with_its_etag_and_survives_a_failure() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = Arc::clone(&hits);
    let base = serve(Router::new().route(
        "/registry.json",
        get(move |headers: HeaderMap| {
            let n = h.fetch_add(1, Ordering::SeqCst);
            async move {
                if n >= 2 {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                if headers.get("if-none-match").is_some_and(|v| v == "\"v1\"") {
                    return StatusCode::NOT_MODIFIED.into_response();
                }
                (
                    [("etag", "\"v1\"")],
                    json!({"models": [{"id": "yolo", "task": "detection"}]}).to_string(),
                )
                    .into_response()
            }
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut env = env_in(dir.path());
    env.registry_url = format!("{base}/registry.json");
    let m = ModelManager::new();
    m.fetch_registry(&env).await;
    assert_eq!(m.registry(&env)[0].id, "yolo");
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".registry_etag")).unwrap(),
        "\"v1\""
    );
    m.fetch_registry(&env).await; // 304
    m.fetch_registry(&env).await; // 500
    assert_eq!(m.registry(&env).len(), 1, "the cached registry stays");
    // A fresh process reads the persisted cache.
    assert_eq!(ModelManager::new().registry(&env)[0].id, "yolo");
}

#[tokio::test]
async fn a_download_completes_and_a_bad_digest_fails_it() {
    let body: &'static [u8] = b"model-bytes";
    let base = serve(Router::new().route("/m.onnx", get(move || async move { body }))).await;
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    let m = ModelManager::new();
    let variants = |digest: &str| {
        json!([{"runtime": "onnx", "url": format!("{base}/m.onnx"), "filename": "m.onnx",
                 "size_bytes": body.len(), "sha256": digest}])
    };
    m.with_registry(dir.path(), |r| r.models = vec![model(variants(&sha(body)))]);
    assert_eq!(m.start_download(&env, "nope"), Err(StartError::NoVariant));
    m.start_download(&env, "yolo").unwrap();
    let done = wait_done(&m, "yolo").await;
    assert_eq!(done.state, DownloadState::Completed, "{done:?}");
    assert_eq!(done.bytes_downloaded, body.len() as u64);
    assert_eq!(std::fs::read(dir.path().join("m.onnx")).unwrap(), body);
    assert!(m.installed(&env, "m"));

    m.with_registry(dir.path(), |r| r.models = vec![model(variants("00"))]);
    m.start_download(&env, "yolo").unwrap();
    let failed = wait_done(&m, "yolo").await;
    assert_eq!(failed.error.as_deref(), Some("sha256 mismatch"));
    assert!(!dir.path().join("m.onnx").exists(), "a bad file is removed");

    m.with_registry(dir.path(), |r| {
        r.models = vec![model(json!([{"runtime": "onnx"}]))]
    });
    assert_eq!(m.start_download(&env, "yolo"), Err(StartError::NoUrl));
}

#[tokio::test]
async fn a_partial_download_resumes_with_a_range() {
    let base = serve(Router::new().route(
        "/m.onnx",
        get(|headers: HeaderMap| async move {
            assert_eq!(headers.get("range").unwrap(), "bytes=4-");
            (StatusCode::PARTIAL_CONTENT, "tail").into_response()
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("m.onnx.tmp"), b"head").unwrap();
    let env = env_in(dir.path());
    let m = ModelManager::new();
    m.with_registry(dir.path(), |r| {
        r.models = vec![model(
            json!([{"url": format!("{base}/m.onnx"), "filename": "m.onnx"}]),
        )]
    });
    m.start_download(&env, "yolo").unwrap();
    assert_eq!(wait_done(&m, "yolo").await.state, DownloadState::Completed);
    assert_eq!(
        std::fs::read(dir.path().join("m.onnx")).unwrap(),
        b"headtail"
    );
}

fn model_ref(board_match: &str, sha256: Option<&str>, source: Option<String>) -> ModelRef {
    ModelRef {
        id: "coco-person".into(),
        runtime: "onnx".into(),
        board_match: board_match.into(),
        sha256: sha256.map(str::to_string),
        source,
        path: None,
    }
}

#[tokio::test]
async fn plugin_models_resolve_from_cache_fetch_or_report_why_not() {
    let body: &'static [u8] = b"weights";
    let base = serve(Router::new().route("/w.onnx", get(move || async move { body }))).await;
    let dir = tempfile::tempdir().unwrap();
    let mut env = env_in(dir.path());
    env.board_hint = Some("Raspberry Pi 4B".into());
    let digest = sha(body);

    // Not cached, no source: needs the model, with the reason.
    let out = resolve_plugin_models(&env, &[model_ref("cpu", Some(&digest), None)], true).await;
    assert_eq!(out[0].state, ResolutionState::NeedsModel);
    assert_eq!(
        out[0].reason.as_deref(),
        Some("coco-person (cpu/onnx) not cached; sideload or provide a reachable source")
    );

    // The generic variant is picked on a board of no named family, then fetched
    // and verified.
    let refs = [
        model_ref("rk3588", Some("ff"), Some(format!("{base}/none"))),
        model_ref("generic", Some(&digest), Some(format!("{base}/w.onnx"))),
    ];
    let out = resolve_plugin_models(&env, &refs, true).await;
    assert_eq!(out[0].state, ResolutionState::Resolved, "{out:?}");
    let fetched = dir.path().join("coco-person-generic.onnx");
    assert_eq!(out[0].path.as_deref(), Some(fetched.to_str().unwrap()));
    assert_eq!(out.len(), 1, "one resolution per model id");

    // Now a verified cache hit, without fetching.
    let out = resolve_plugin_models(&env, &refs, false).await;
    assert_eq!(out[0].state, ResolutionState::Resolved);

    // A digest the fetched bytes do not match.
    std::fs::remove_file(&fetched).unwrap();
    let bad = [model_ref(
        "generic",
        Some("00"),
        Some(format!("{base}/w.onnx")),
    )];
    let out = resolve_plugin_models(&env, &bad, true).await;
    assert_eq!(out[0].state, ResolutionState::VerifyFailed);
    assert!(!fetched.exists());

    // A bundled model resolves to its archive path.
    let mut bundled = model_ref("generic", None, None);
    bundled.path = Some("models/a.onnx".into());
    let out = resolve_plugin_models(&env, &[bundled], true).await;
    assert_eq!(out[0].to_json()["path"], "models/a.onnx");
}

#[test]
fn a_manifest_entry_needs_an_id_and_a_runtime() {
    let r = ModelRef::from_manifest(&json!({"id": " m ", "runtime": "rknn"})).unwrap();
    assert_eq!((r.id.as_str(), r.board_match.as_str()), ("m", "generic"));
    assert!(ModelRef::from_manifest(&json!({"id": "m"})).is_none());
    assert!(ModelRef::from_manifest(&json!("m")).is_none());
}

#[test]
fn a_registry_credential_is_keyed_by_host() {
    let dir = tempfile::tempdir().unwrap();
    let creds = dir.path().join("auth.json");
    std::fs::write(
        &creds,
        json!({"models.example.com": "tok", "b.example.com": "Basic abc",
               "c.example.com": {"header": "X-Key", "value": "k"}})
        .to_string(),
    )
    .unwrap();
    let h = |url: &str| registry_auth_header(url, &creds);
    assert_eq!(
        h("https://models.example.com/a"),
        Some(("Authorization".into(), "Bearer tok".into()))
    );
    assert_eq!(h("https://b.example.com/a").unwrap().1, "Basic abc");
    assert_eq!(
        h("https://c.example.com/a"),
        Some(("X-Key".into(), "k".into()))
    );
    assert_eq!(h("https://other.example.com/a"), None);
    assert_eq!(
        registry_auth_header("https://models.example.com", &dir.path().join("x")),
        None
    );
}
