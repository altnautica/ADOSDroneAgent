//! Model registry, inference and capability resolution.

use ados_vision::mot::MotConfig;

use super::passes::Found;
use super::*;

impl VisionEngine {
    /// Register one of the engine's own configured models. Engine-run models are
    /// loaded on the backend now (a load failure falls back to recording the
    /// model without a loaded handle, so a missing model file or sidecar never
    /// rejects the registration). Returns the resolved execution and whether a
    /// backend model was loaded.
    pub async fn register_model(&self, meta: ModelMetadata) -> Result<(ModelExecution, bool)> {
        let (_, execution, had_backend) = self.insert_model(None, meta).await?;
        Ok((execution, had_backend))
    }

    /// Register a plugin's model under the plugin's namespace
    /// ([`owned_model_id`]). Refused when the namespaced id is held by someone
    /// else, or when the plugin already holds [`MAX_MODELS_PER_OWNER`] other
    /// models. Returns the registry id, the execution and whether a backend
    /// model was loaded.
    pub async fn register_owned_model(
        &self,
        owner: &str,
        mut meta: ModelMetadata,
    ) -> Result<(String, ModelExecution, bool)> {
        if owner.is_empty() || meta.id.is_empty() {
            return Err(anyhow!("a plugin model needs an owner and an id"));
        }
        meta.id = owned_model_id(owner, &meta.id);
        self.insert_model(Some(owner.to_string()), meta).await
    }

    pub(super) async fn insert_model(
        &self,
        owner: Option<String>,
        meta: ModelMetadata,
    ) -> Result<(String, ModelExecution, bool)> {
        let execution = meta.execution;
        let loaded: Option<Arc<dyn LoadedModel>> = if execution == ModelExecution::EngineRun {
            match run_blocking(|| self.backend.load(&meta)) {
                Ok(m) => Some(Arc::from(m)),
                Err(e) => {
                    tracing::warn!(model = %meta.id, error = %e, "model_load_failed; recorded without backend");
                    None
                }
            }
        } else {
            None
        };
        let had_backend = loaded.is_some();
        // A self-describing model file may refine the registered metadata (its
        // head, classes or input size); the registry records what actually runs.
        let meta = loaded
            .as_ref()
            .and_then(|m| m.resolved_metadata().cloned())
            .map(|resolved| ModelMetadata {
                id: meta.id.clone(),
                ..resolved
            })
            .unwrap_or(meta);
        let id = meta.id.clone();
        let mut models = self.models.lock().await;
        if let Some(owner) = owner.as_deref() {
            match models.get(&id) {
                Some(existing) if existing.owner.as_deref() != Some(owner) => {
                    return Err(anyhow!("model id {id} is registered by someone else"));
                }
                Some(_) => {}
                None => {
                    let held = models
                        .values()
                        .filter(|m| m.owner.as_deref() == Some(owner))
                        .count();
                    if held >= MAX_MODELS_PER_OWNER {
                        return Err(anyhow!(
                            "plugin {owner} already holds {MAX_MODELS_PER_OWNER} registered models"
                        ));
                    }
                }
            }
        }
        models.insert(
            id.clone(),
            RegisteredModel {
                meta,
                owner,
                loaded,
            },
        );
        Ok((id, execution, had_backend))
    }

    /// Drop every model `owner` registered, and their timings. Called when the
    /// plugin host stops serving the plugin. Returns how many were dropped.
    pub async fn unregister_owner(&self, owner: &str) -> usize {
        let removed: Vec<String> = {
            let mut models = self.models.lock().await;
            let ids: Vec<String> = models
                .iter()
                .filter(|(_, m)| m.owner.as_deref() == Some(owner))
                .map(|(id, _)| id.clone())
                .collect();
            for id in &ids {
                models.remove(id);
            }
            ids
        };
        let mut timings = self.timings.lock().await;
        for id in &removed {
            timings.remove(id);
        }
        removed.len()
    }

    /// Number of registered models.
    pub async fn model_count(&self) -> usize {
        self.models.lock().await.len()
    }

    /// Registered model ids whose task (kind) matches `kind`, sorted for a
    /// deterministic result. Lets a consumer request perception by TASK ("a
    /// detection model", "a depth model") instead of naming one global
    /// detector, so several tasks can be selected and paced together.
    pub async fn models_for_kind(&self, kind: ados_protocol::framebus::ModelKind) -> Vec<String> {
        let models = self.models.lock().await;
        let mut ids: Vec<String> = models
            .values()
            .filter(|m| m.meta.kind == kind)
            .map(|m| m.meta.id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// A read-back of every registered model (id, task, execution, whether a
    /// backend loaded, output classes), sorted by id. The GCS vision hub shows
    /// this so an operator sees every model loaded on the drone, not only the
    /// ones actively publishing detections.
    pub async fn list_models(&self) -> Vec<ados_protocol::framebus::ModelInfo> {
        let models = self.models.lock().await;
        // Lock order models → timings (record_timing only ever holds timings).
        let timings = self.timings.lock().await;
        let backend_capable = self.backend.is_inference_capable();
        let mut out: Vec<ados_protocol::framebus::ModelInfo> = models
            .values()
            .map(|m| {
                let t = timings.get(&m.meta.id);
                ados_protocol::framebus::ModelInfo {
                    id: m.meta.id.clone(),
                    kind: m.meta.kind,
                    execution: m.meta.execution,
                    backend_loaded: m.loaded.is_some(),
                    output_classes: m.meta.output_classes.clone(),
                    fps: t.map(|t| t.fps()).unwrap_or(0.0),
                    latency_ms: t.map(|t| t.ewma_latency_ms).unwrap_or(0.0),
                    // A model runs a real detector only when its file loaded AND the
                    // engine's backend is inference-capable (a mock backend is not),
                    // so a placeholder is never presented as a working detector.
                    is_inference_capable: m.loaded.is_some() && backend_capable,
                }
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Resolve a perception capability: the first inference-capable registered
    /// model of `kind` whose `output_classes` covers `class` (or any model of
    /// that kind when `class` is `None`), by id order. `None` when nothing
    /// matches — the honest "this node cannot do that" answer instead of
    /// hand-picking a global detector.
    ///
    /// Only inference-capable models resolve: a mock-backed or failed-to-load
    /// model is never returned as a working capability. The result is
    /// deterministic because [`Self::list_models`] is sorted by id.
    pub async fn resolve_capability(
        &self,
        kind: ados_protocol::framebus::ModelKind,
        class: Option<&str>,
    ) -> Option<ados_protocol::framebus::ModelInfo> {
        self.list_models()
            .await
            .into_iter()
            .filter(|m| m.kind == kind && m.is_inference_capable)
            .find(|m| match class {
                Some(c) => m.output_classes.iter().any(|oc| oc == c),
                None => true,
            })
    }

    /// Run inference for `model_id` on a frame, serialized on the accelerator
    /// lease. Returns the detections. Errors when the model is unknown, is
    /// plugin-side (the plugin must run it), or has no loaded backend model.
    pub async fn infer(
        &self,
        model_id: &str,
        frame: &[u8],
        width: u32,
        height: u32,
        format: FrameFormat,
    ) -> Result<Vec<Detection>> {
        self.run_model(None, model_id, frame, width, height, format)
            .await
    }

    /// [`Self::infer`] on behalf of plugin `owner`. `model_id` names the
    /// plugin's own model ([`owned_model_id`]) when it has one by that id, else
    /// one of the engine's configured models. Another plugin's model is refused.
    pub async fn infer_for(
        &self,
        owner: &str,
        model_id: &str,
        frame: &[u8],
        width: u32,
        height: u32,
        format: FrameFormat,
    ) -> Result<Vec<Detection>> {
        self.run_model(Some(owner), model_id, frame, width, height, format)
            .await
    }

    pub(super) async fn run_model(
        &self,
        caller: Option<&str>,
        model_id: &str,
        frame: &[u8],
        width: u32,
        height: u32,
        format: FrameFormat,
    ) -> Result<Vec<Detection>> {
        let min_conf = self.policy.confidence_threshold;
        let pass = self
            .run_model_core(
                caller, model_id, frame, width, height, format, None, min_conf, min_conf,
            )
            .await?;
        if pass.result.is_ok() {
            let now_ms = self.now_ms() as i64;
            self.record_timing(&pass.key, pass.latency_ms, now_ms).await;
        }
        pass.result.map(|found| found.detections)
    }

    /// One pass of an engine model inside a detector batch, on the whole
    /// frame or on `window` of it (see [`LoadedModel::infer_window`]), with no
    /// timing record: the batch records its own. A whole-frame pass publishes
    /// the boxes at `vision.whole_frame_conf` or above, a window (the crop
    /// around a designated subject) those at `vision.confidence_threshold`.
    pub(super) async fn run_pass(
        &self,
        model_id: &str,
        frame: &[u8],
        width: u32,
        height: u32,
        format: FrameFormat,
        window: Option<&ados_protocol::framebus::BoundingBox>,
    ) -> Result<Pass> {
        let min_conf = match window {
            None => self.policy.whole_frame_conf,
            Some(_) => self.policy.confidence_threshold,
        };
        // A person partly hidden or far off scores low but is still there: the
        // tracker takes boxes far below the published threshold, to extend the
        // tracks it holds.
        let weak_from = if self.tracker_enabled {
            min_conf.min(MotConfig::default().low_score)
        } else {
            min_conf
        };
        self.run_model_core(
            None, model_id, frame, width, height, format, window, min_conf, weak_from,
        )
        .await
    }

    /// Run the model under the accelerator lease, on the whole frame or on
    /// `window` of it resized to the model's input, splitting the detections at
    /// `min_conf` and dropping those below `weak_from` ([`Found`]). The outer
    /// error is a refusal (unknown, plugin-side or unloaded model, closed
    /// lease).
    #[allow(clippy::too_many_arguments)]
    async fn run_model_core(
        &self,
        caller: Option<&str>,
        model_id: &str,
        frame: &[u8],
        width: u32,
        height: u32,
        format: FrameFormat,
        window: Option<&ados_protocol::framebus::BoundingBox>,
        min_conf: f32,
        weak_from: f32,
    ) -> Result<Pass> {
        // Acquire the accelerator lease for the duration of the inference so two
        // models never contend for the shared NPU. The permit is held across the
        // blocking call below. While queued, this call is counted as a priority
        // waiter so a depth run stands aside for it.
        let _permit = {
            let _waiting = super::depth::PriorityWaiter::new(&self.priority_waiters);
            self.accel_lease
                .acquire()
                .await
                .map_err(|_| anyhow!("accelerator lease closed"))?
        };

        // Take a handle on the loaded model and release the registry lock before
        // the (possibly slow) backend call, so model listing and registration
        // never wait behind an inference.
        let (key, loaded, input, reads) = {
            let models = self.models.lock().await;
            let key = match caller {
                Some(owner) => {
                    let owned = owned_model_id(owner, model_id);
                    if models.contains_key(&owned) {
                        owned
                    } else {
                        model_id.to_string()
                    }
                }
                None => model_id.to_string(),
            };
            let reg = models
                .get(&key)
                .ok_or_else(|| anyhow!("unknown model {model_id}"))?;
            if let (Some(owner), Some(holder)) = (caller, reg.owner.as_deref()) {
                if holder != owner {
                    return Err(anyhow!("model {model_id} belongs to another plugin"));
                }
            }
            if reg.meta.execution == ModelExecution::PluginSide {
                return Err(anyhow!(
                    "model {model_id} is plugin-side; the plugin runs it"
                ));
            }
            let loaded = reg
                .loaded
                .clone()
                .ok_or_else(|| anyhow!("model {model_id} has no loaded backend"))?;
            let input = (reg.meta.input_width, reg.meta.input_height);
            (key, loaded, input, reg.meta.input_format)
        };
        // A detector batch comes converted; a plugin's own inference names the
        // frame as the camera published it.
        let rgb = if reads == FrameFormat::Rgb24 {
            self.to_rgb24(frame, width, height, format)
        } else {
            None
        };
        let (frame, format) = rgb
            .as_ref()
            .map_or((frame, format), |r| (r.pixels(), FrameFormat::Rgb24));
        let t0 = std::time::Instant::now();
        let result = run_blocking(|| match window {
            None => loaded.infer(frame, width, height, format),
            Some(w) => loaded.infer_window(frame, width, height, format, w, input.0, input.1),
        })
        .map(|found| Found::split(found, min_conf, weak_from));
        Ok(Pass {
            key,
            latency_ms: t0.elapsed().as_secs_f32() * 1000.0,
            stages: loaded.last_stages(),
            result,
        })
    }
}

/// One model pass: the registry key it ran under, its time, the backend's
/// stage times when it measures them, and the inference result.
pub(super) struct Pass {
    pub(super) key: String,
    pub(super) latency_ms: f32,
    pub(super) stages: Option<crate::backend::StageTimes>,
    pub(super) result: Result<Found>,
}
