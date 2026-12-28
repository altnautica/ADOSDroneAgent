//! The accelerator sidecar IPC client.

use super::*;

mod wire;
use wire::*;
#[cfg(all(test, unix))]
pub(super) use wire::{map_get, mv};

/// Cap on a single framed message, matching the sidecar's `MAX_FRAME_BYTES`.
#[cfg(unix)]
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// How long one liveness observation of a sidecar is trusted before it is
/// re-taken. Short enough that a sidecar that died reads as not-capable within
/// a single `/api/status` poll, long enough that a status flood does not open a
/// socket per request.
const SIDECAR_LIVENESS_TTL: Duration = Duration::from_secs(3);

/// How long a refused inference counts against a sidecar. It expires so a caller
/// that infers only on a capable model tries a recovered sidecar again.
const SIDECAR_REFUSAL_HOLD: Duration = Duration::from_secs(60);

/// How long the engine waits for one inference. A stuck device otherwise holds
/// the accelerator and freezes every model behind it. Longer than the sidecar's
/// own limit (`RUN_DEADLINE_S` in `sidecar_server.py`), past which it exits
/// to be restarted.
const RUN_TIMEOUT: Duration = Duration::from_secs(3);

/// How long the engine waits for a model to load: reading a large file and
/// compiling it for the device takes seconds. Longer than the sidecar's
/// `LOAD_DEADLINE_S`.
const LOAD_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a health answer may take. The sidecar's first one imports the
/// vendor runtime and can miss this; it then reads as not ready until the next
/// observation.
const HEALTH_TIMEOUT: Duration = Duration::from_millis(500);

/// An IPC client to the Python accelerator sidecar. The sidecar owns the vendor
/// NPU runtime (RKNN on Rockchip, HailoRT on a Pi AI HAT); this backend forwards
/// `load_model` and `infer` requests to it and decodes the detection reply.
///
/// The socket path is resolved once at construction. A load or infer call that
/// cannot reach the sidecar returns an error, which the engine treats as a
/// degraded model (it falls back to the mock model for that registration) so a
/// missing sidecar never crashes the engine.
pub struct SidecarBackend {
    socket_path: String,
    name: String,
    /// How long an inference may take before it counts as a refusal.
    run_timeout: Duration,
    /// Observed liveness of the sidecar behind `socket_path`, shared with every
    /// model this backend loads so a real exchange updates the same state the
    /// status surface reads.
    health: Arc<SidecarHealth>,
}

/// Observed liveness of one sidecar socket.
///
/// [`SidecarBackend::load`] cannot tell whether the sidecar is up — the
/// handshake is deliberately deferred to the first `infer` so the registry
/// records the model either way. Without this, capability fell through to the
/// trait default `true`, so `/api/status` advertised `perception_tier: "local"`
/// for a socket nothing was listening on: a permanently empty detection stream
/// reported as a working accelerator.
#[derive(Debug, Default)]
struct SidecarHealth {
    /// The most recent observation: when it was taken, and whether the sidecar
    /// answered. `None` until the first attempt.
    last: Mutex<Option<(Instant, bool)>>,
    /// When the sidecar last answered an inference with an error; cleared by
    /// the next one that succeeds.
    refused_at: Mutex<Option<Instant>>,
    /// What the last failed observation said; kept past a recovery, so it is
    /// read only while the backend is not capable.
    reason: Mutex<String>,
}

/// The reason given for a sidecar that cannot be reached: the socket error
/// names a path and an errno, which tell an operator nothing.
const NOT_ANSWERING: &str = "the accelerator service is not running";
/// The reason given for a sidecar that took a request and never answered it.
const TIMED_OUT: &str = "the accelerator did not answer in time";

impl SidecarHealth {
    /// Record the outcome of a real exchange or a health probe.
    fn record(&self, reachable: bool) {
        *self.last.lock().expect("sidecar health lock") = Some((Instant::now(), reachable));
    }

    /// The last observation while it is still inside [`SIDECAR_LIVENESS_TTL`].
    fn fresh(&self) -> Option<bool> {
        match *self.last.lock().expect("sidecar health lock") {
            Some((at, reachable)) if at.elapsed() < SIDECAR_LIVENESS_TTL => Some(reachable),
            _ => None,
        }
    }

    /// Record why the sidecar cannot infer.
    fn record_reason(&self, reason: impl Into<String>) {
        *self.reason.lock().expect("sidecar health lock") = reason.into();
    }

    /// Record what the sidecar answered an inference with.
    fn record_answer(&self, ok: bool) {
        *self.refused_at.lock().expect("sidecar health lock") = (!ok).then(Instant::now);
    }

    /// Whether the sidecar recently refused to infer and has not since run one.
    fn refusing(&self) -> bool {
        self.refused_at
            .lock()
            .expect("sidecar health lock")
            .is_some_and(|at| at.elapsed() < SIDECAR_REFUSAL_HOLD)
    }
}

/// Does the sidecar answer, and say that its vendor runtime loads and finds its
/// device?
///
/// Neither a `Path::exists` nor a connect can tell: a sidecar killed with
/// SIGKILL leaves its socket inode behind, and one on a host without the vendor
/// runtime takes connections and can infer nothing. The error is the reason in
/// an operator's words.
fn probe_sidecar(socket_path: &str) -> Result<(), String> {
    let reply = round_trip(socket_path, &health_request(), HEALTH_TIMEOUT)
        .map_err(|e| unreachable_reason(&e).to_string())?;
    check_ok(&reply).map_err(|e| e.to_string())
}

/// Why an exchange that got no reply failed.
fn unreachable_reason(e: &anyhow::Error) -> &'static str {
    if is_timeout(e) {
        TIMED_OUT
    } else {
        NOT_ANSWERING
    }
}

impl SidecarBackend {
    /// `name` is the accelerator the sidecar owns behind this socket — "rknn"
    /// (Rockchip) or "hailo" (a Hailo-8 on a Pi AI HAT). The wire
    /// protocol is identical; only the socket and the reported name differ,
    /// because the vendor runtime lives in the Python sidecar, not here.
    pub fn new(socket_path: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            socket_path: socket_path.into(),
            name: name.into(),
            run_timeout: RUN_TIMEOUT,
            health: Arc::new(SidecarHealth::default()),
        }
    }

    /// Give up on an inference after `limit`.
    #[cfg(all(test, unix))]
    pub(super) fn giving_up_after(mut self, limit: Duration) -> Self {
        self.run_timeout = limit;
        self
    }

    pub fn socket_path(&self) -> &str {
        &self.socket_path
    }
}

struct SidecarModel {
    socket_path: String,
    model_id: String,
    model_path: String,
    input_w: u32,
    input_h: u32,
    input_format: String,
    class_labels: Vec<String>,
    /// The output-head layout the sidecar must decode with (`yolov8` | `yolov5` | `yolox`).
    head: String,
    /// Whether `load_model` has been sent to the sidecar this session. The
    /// sidecar keeps loaded models across connections, so we send the load
    /// handshake once (lazily, on the first infer) and re-send it only if the
    /// sidecar reports the model is no longer loaded (it was restarted).
    loaded: Mutex<bool>,
    run_timeout: Duration,
    /// The backend's liveness state. Every exchange this model makes updates
    /// it, so the capability the status surface reads is the outcome of real
    /// traffic rather than a guess.
    health: Arc<SidecarHealth>,
}

impl VisionBackend for SidecarBackend {
    fn load(&self, meta: &ModelMetadata) -> Result<Box<dyn LoadedModel>> {
        // Capture the load parameters; the sidecar handshake is deferred to the
        // first infer so the registry can record the model even when the sidecar
        // is not up yet (a missing model_path degrades to an unreachable sidecar
        // at infer time, which the engine treats as a degraded model).
        Ok(Box::new(SidecarModel {
            socket_path: self.socket_path.clone(),
            model_id: meta.id.clone(),
            model_path: meta.model_path.clone().unwrap_or_default(),
            input_w: meta.input_width,
            input_h: meta.input_height,
            input_format: fmt_str(meta.input_format).to_string(),
            class_labels: meta.output_classes.clone(),
            head: head_str(meta.head).to_string(),
            loaded: Mutex::new(false),
            run_timeout: self.run_timeout,
            health: Arc::clone(&self.health),
        }))
    }
    fn name(&self) -> &str {
        &self.name
    }

    /// Capable only while the sidecar is actually answering.
    ///
    /// The vendor runtime is in another process, so "the backend was selected"
    /// says nothing about whether inference can run: the sidecar may never have
    /// started, may have died, or may have been killed with its socket inode
    /// left behind. A recent real exchange is the strongest evidence and is
    /// used when there is one; otherwise a health request answers, and the
    /// result is cached for [`SIDECAR_LIVENESS_TTL`] so a status poll never
    /// turns into a health request each.
    ///
    /// A sidecar that answers inference with an error is not capable either:
    /// its process is up, but the runtime or the device behind it is not.
    fn is_inference_capable(&self) -> bool {
        let reachable = self.health.fresh().unwrap_or_else(|| {
            let probed = probe_sidecar(&self.socket_path);
            self.health.record(probed.is_ok());
            let reachable = probed.is_ok();
            if let Err(reason) = probed {
                self.health.record_reason(reason);
            }
            reachable
        });
        reachable && !self.health.refusing()
    }

    fn unavailable_reason(&self) -> Option<String> {
        (!self.is_inference_capable()).then(|| {
            self.health
                .reason
                .lock()
                .expect("sidecar health lock")
                .clone()
        })
    }
}

impl SidecarModel {
    /// One round trip that also records what it learned about the sidecar.
    ///
    /// Every exchange this model makes is evidence of liveness, and it is
    /// stronger evidence than a health probe, so the capability the status
    /// surface reads tracks real traffic: an infer that reaches the sidecar
    /// marks it reachable, and the first one that cannot marks it dead. A
    /// sidecar that took the request and never answered is up and cannot
    /// infer, which is a refusal: a health probe could call it well again.
    fn exchange(&self, req: &rmpv::Value, timeout: Duration) -> Result<rmpv::Value> {
        let out = round_trip(&self.socket_path, req, timeout);
        let timed_out = out.as_ref().is_err_and(is_timeout);
        self.health.record(out.is_ok() || timed_out);
        if let Err(e) = &out {
            self.health.record_reason(unreachable_reason(e));
        }
        if timed_out {
            self.health.record_answer(false);
        }
        out
    }

    /// Send `load_model` to the sidecar once. Idempotent: a no-op after the
    /// first success until [`mark_unloaded`] resets it.
    fn ensure_loaded(&self) -> Result<()> {
        let mut loaded = self.loaded.lock().expect("rknn load lock");
        if *loaded {
            return Ok(());
        }
        let req = load_request(
            &self.model_id,
            &self.model_path,
            self.input_w,
            self.input_h,
            &self.input_format,
            &self.class_labels,
            &self.head,
        );
        let resp = self.exchange(&req, LOAD_TIMEOUT)?;
        check_ok(&resp).context("sidecar load_model")?;
        *loaded = true;
        Ok(())
    }

    fn mark_unloaded(&self) {
        *self.loaded.lock().expect("rknn load lock") = false;
    }

    fn run_infer(
        &self,
        frame: &[u8],
        width: u32,
        height: u32,
        fmt: &str,
    ) -> Result<Vec<Detection>> {
        self.ensure_loaded()?;
        let req = frame_request("infer", &self.model_id, frame, width, height, fmt);
        let resp = self.exchange(&req, self.run_timeout)?;
        match decode_detections(&resp) {
            Ok(dets) => Ok(dets),
            Err(e) if is_not_loaded(&e) => {
                // The sidecar restarted and dropped the model: reload once and retry.
                self.mark_unloaded();
                self.ensure_loaded()?;
                let resp2 = self.exchange(&req, self.run_timeout)?;
                decode_detections(&resp2)
            }
            Err(e) => Err(e),
        }
    }
}

impl LoadedModel for SidecarModel {
    fn infer(
        &self,
        frame: &[u8],
        width: u32,
        height: u32,
        format: FrameFormat,
    ) -> Result<Vec<Detection>> {
        let ran = self.run_infer(frame, width, height, fmt_str(format));
        // An error while the sidecar is up is its own answer: it cannot run
        // this model (no vendor runtime, no device, a model it refused).
        if self.health.fresh() == Some(true) {
            self.health.record_answer(ran.is_ok());
            // A timeout already recorded its own reason, in the exchange.
            if let Some(e) = ran.as_ref().err().filter(|e| !is_timeout(e)) {
                self.health.record_reason(e.root_cause().to_string());
            }
        }
        ran
    }

    fn embed(
        &self,
        crop: &[u8],
        width: u32,
        height: u32,
        format: FrameFormat,
    ) -> Result<Option<Vec<f32>>> {
        let fmt = fmt_str(format);
        self.ensure_loaded()?;
        let req = embed_request(&self.model_id, crop, width, height, fmt);
        let resp = self.exchange(&req, self.run_timeout)?;
        match decode_embedding(&resp) {
            Ok(emb) => Ok(Some(emb)),
            Err(e) if is_not_loaded(&e) => {
                // The sidecar restarted and dropped the model: reload + retry once.
                self.mark_unloaded();
                self.ensure_loaded()?;
                let resp2 = self.exchange(&req, self.run_timeout)?;
                decode_embedding(&resp2).map(Some)
            }
            Err(e) => Err(e),
        }
    }

    fn infer_dense(
        &self,
        frame: &[u8],
        width: u32,
        height: u32,
        format: FrameFormat,
    ) -> Result<DenseMap> {
        let fmt = fmt_str(format);
        self.ensure_loaded()?;
        let req = frame_request("dense", &self.model_id, frame, width, height, fmt);
        let resp = self.exchange(&req, self.run_timeout)?;
        match decode_dense(&resp) {
            Ok(map) => Ok(map),
            Err(e) if is_not_loaded(&e) => {
                // The sidecar restarted and dropped the model: reload + retry once.
                self.mark_unloaded();
                self.ensure_loaded()?;
                decode_dense(&self.exchange(&req, self.run_timeout)?)
            }
            Err(e) => Err(e),
        }
    }
}
