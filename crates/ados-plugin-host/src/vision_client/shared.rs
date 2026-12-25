//! Push arming and request routing over the shared connection state.

use super::*;

impl Push {
    pub(super) fn method(self) -> &'static str {
        match self {
            Self::Frames => methods::SUBSCRIBE_FRAMES,
            Self::Detections => methods::SUBSCRIBE_DETECTIONS,
        }
    }

    pub(super) fn capability(self) -> &'static str {
        match self {
            Self::Frames => "vision.frame.read",
            Self::Detections => "vision.detection.subscribe",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Frames => "frame",
            Self::Detections => "detection",
        }
    }
}

impl Shared {
    pub(super) fn push_state(&self, push: Push) -> &Mutex<PushState> {
        match push {
            Push::Frames => &self.frame_push,
            Push::Detections => &self.detection_push,
        }
    }

    /// A plugin subscribed: record the want and arm the current connection.
    /// `embeddings` asks the engine for per-detection appearance embeddings;
    /// once any subscriber asked, the push keeps carrying them (the engine
    /// strips nothing on this connection, and plugins that did not ask ignore
    /// the extra attributes).
    pub(super) async fn arm(&self, push: Push, embeddings: bool) {
        let mut state = self.push_state(push).lock().await;
        state.wanted = true;
        state.embeddings |= embeddings;
        self.arm_locked(push, &mut state).await;
    }

    /// A new connection is up: re-arm every push a plugin has asked for.
    pub(super) async fn rearm(&self, push: Push) {
        let mut state = self.push_state(push).lock().await;
        if state.wanted {
            self.arm_locked(push, &mut state).await;
        }
    }

    pub(super) async fn arm_locked(&self, push: Push, state: &mut PushState) {
        // Armed with what is wanted already: nothing to do. A first request
        // for embeddings on an armed push re-subscribes so the engine restarts
        // the push with them.
        if state.armed && state.armed_embeddings == state.embeddings {
            return;
        }
        if !self.connected.load(Ordering::Acquire) {
            tracing::debug!(
                push = push.label(),
                "vision engine not connected; push arms when it connects"
            );
            return;
        }
        let args = if state.embeddings {
            Value::Map(vec![(Value::from("embeddings"), Value::Boolean(true))])
        } else {
            Value::Map(vec![])
        };
        match self.request(push.method(), push.capability(), &args).await {
            Ok(_) => {
                state.armed = true;
                state.armed_embeddings = state.embeddings;
                tracing::info!(
                    push = push.label(),
                    embeddings = state.embeddings,
                    "vision push armed on the engine connection"
                );
            }
            Err(e) => {
                tracing::warn!(push = push.label(), error = %e, "vision push could not be armed");
            }
        }
    }

    /// Install or clear the connection. Holds both push locks (lock order:
    /// push states, then `request`) so no arm can straddle the swap, and resets
    /// `armed`: the engine's push subscription is per connection.
    pub(super) async fn set_connection(&self, conn: Option<RequestChannel>) {
        let mut frames = self.frame_push.lock().await;
        let mut detections = self.detection_push.lock().await;
        let mut request = self.request.lock().await;
        self.connected.store(conn.is_some(), Ordering::Release);
        *request = conn;
        frames.armed = false;
        frames.armed_embeddings = false;
        detections.armed = false;
        detections.armed_embeddings = false;
    }

    /// Send one request envelope toward the engine and await the response with
    /// its `request_id`, for at most [`VISION_REQUEST_TIMEOUT`]. No connection,
    /// a transport failure, or an engine `error` becomes a [`VisionRpcError`]
    /// the host surfaces to the plugin verbatim.
    pub(super) async fn request(
        &self,
        method: &str,
        capability: &str,
        args: &Value,
    ) -> Result<Value, VisionRpcError> {
        let id = format!("vis-{}", self.next_request.fetch_add(1, Ordering::Relaxed));
        let env = Envelope {
            version: PROTOCOL_VERSION,
            kind: "request".to_string(),
            method: method.to_string(),
            capability: capability.to_string(),
            args: args.clone(),
            request_id: id.clone(),
            token: String::new(),
            error: None,
        };
        let frame = env
            .encode_frame()
            .map_err(|e| VisionRpcError(format!("encode failed: {e}")))?;

        let Some(chan) = self.request.lock().await.clone() else {
            return Err(VisionRpcError(VISION_ENGINE_UNAVAILABLE.to_string()));
        };
        let (tx, rx) = oneshot::channel();
        // Listed before the frame goes out: the answer may beat this task back.
        chan.pending.map().insert(id.clone(), tx);
        let _waiting = Waiting {
            pending: chan.pending.clone(),
            id,
        };
        let answered = async {
            if chan.frames.send(frame).await.is_err() {
                return Err(VisionRpcError(VISION_ENGINE_UNAVAILABLE.to_string()));
            }
            match rx.await {
                Ok(reply) => reply.map_err(VisionRpcError),
                Err(_) => Err(VisionRpcError("vision engine closed".to_string())),
            }
        };
        tokio::time::timeout(VISION_REQUEST_TIMEOUT, answered)
            .await
            .unwrap_or_else(|_| Err(VisionRpcError(VISION_ENGINE_TIMEOUT.to_string())))
    }
}
