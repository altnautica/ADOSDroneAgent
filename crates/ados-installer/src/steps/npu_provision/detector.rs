//! The default detector model fetch and the vision config block.

use std::future::Future;
use std::path::Path;

use ados_config::store::{section, update_config};
use ados_hal_probe::board_sidecar::BoardFingerprint;
use ados_vision_models::{
    active_detector, enable_vision, select_detector, ModelEnv, ModelManager, SelectError, Selected,
};
use serde_norway::Value as Yaml;

/// The model environment of `board` for a detector pick: the live vision
/// config, with the `auto` backend, so a `.rknn` variant built for the board's
/// RKNN platform wins and a platform the registry has no `.rknn` file for takes
/// the ONNX variant instead of coming up with no detector. `identity` names
/// the SoC of a board the profiles do not list. A Hailo accelerator is left out:
/// its detector comes with its own packages ([`super::hailo`]), and this pick is
/// what runs without one.
fn model_env(config: &Path, board: &BoardFingerprint, identity: &str) -> Result<ModelEnv, String> {
    let board = serde_json::to_value(board).map_err(|e| e.to_string())?;
    let mut env = ModelEnv::for_board(config, &board, &ados_protocol::paths::etc_dir(), false);
    env.backend = "auto".to_string();
    if env.platform().is_none() {
        env.board = Some(identity.to_string());
    }
    Ok(env)
}

/// Run `future` to its end. Steps run synchronously on the installer's
/// `#[tokio::main]` thread, where a nested `block_on` panics, so it runs on a
/// thread of its own with its own runtime.
fn run_blocking<T: Send>(
    future: impl Future<Output = Result<T, String>> + Send,
) -> Result<T, String> {
    std::thread::scope(|s| {
        s.spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?
                .block_on(future)
        })
        .join()
        .unwrap_or_else(|_| Err("the model download thread died".to_string()))
    })
}

/// Fetch the detector the registry recommends for `board` and write it into
/// `config`, so the engine comes up already detecting. Returns the runtime of
/// the new detector (`rknn` or `onnx`), and `None` when nothing was written:
/// the config already names a detector (an operator's choice is never
/// replaced), or the registry has none this board runs. An unreachable registry
/// or a failed download is an error.
pub(super) fn provision_detector(
    config: &Path,
    board: &BoardFingerprint,
    identity: &str,
) -> Result<Option<String>, String> {
    if let Some(id) = active_detector(config) {
        tracing::info!(model = %id, "a detector is already configured; leaving it");
        return Ok(None);
    }
    let env = model_env(config, board, identity)?;
    let models = ModelManager::new();
    let id = run_blocking(async {
        models.fetch_registry(&env).await;
        if models.registry(&env).is_empty() && !env.registry_url.is_empty() {
            return Err(format!(
                "the model registry {} could not be read",
                env.registry_url
            ));
        }
        let Some(id) = models.recommended(&env, "detection") else {
            return Ok(None);
        };
        models
            .fetch(&env, &id)
            .await
            .map_err(|e| format!("fetching the detector model {id} failed: {e}"))?;
        Ok(Some(id))
    })?;
    let Some(id) = id else {
        tracing::info!("no detection model in the registry runs on this board");
        return Ok(None);
    };
    let Selected { choice, .. } = select_detector(&env, &models.registry(&env), config, &id, None)
        .map_err(|e| match e {
            SelectError::NotADetector(task) => format!("{id} is a {task} model"),
            SelectError::NotInstalled => format!("{id} is not in {}", env.models_dir.display()),
            SelectError::Config(e) => format!("writing the vision.detector block failed: {e}"),
        })?;
    tracing::info!(
        model = %choice.model_id,
        path = %choice.model_path,
        runtime = ?choice.runtime,
        classes = choice.labels.len(),
        "detector model fetched and configured"
    );
    Ok(choice.runtime)
}

/// Turn on the vision config: `vision.enabled`, the frame tap the engine reads
/// the flight camera from, and `vision.backend` set to `backend` when a
/// detector was just written, else kept, else `default_backend`. Every other
/// key survives. Returns the backend the config now names.
pub(super) fn enable_vision_config(
    config_path: &Path,
    backend: Option<&str>,
    default_backend: &str,
) -> Result<String, String> {
    update_config(config_path, |root| {
        enable_vision(root);
        let vision = section(root, "vision");
        let backend = backend
            .or_else(|| vision.get("backend").and_then(Yaml::as_str))
            .filter(|b| !b.is_empty())
            .unwrap_or(default_backend)
            .to_string();
        vision.insert("backend".into(), backend.as_str().into());
        Ok(backend)
    })
    .map(|write| write.value)
    .map_err(|e| format!("writing the vision config failed: {e}"))
}
