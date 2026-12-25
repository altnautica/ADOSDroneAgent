//! The connection task: dial, read, and dispatch engine frames.

use super::*;

/// The connection task: connect, serve until the engine goes away, clear the
/// connection, wait the fixed interval, repeat. Forever.
pub(super) async fn run(shared: Arc<Shared>, path: PathBuf, interval: Duration) {
    // One line per outage, not one per attempt.
    let mut reported_absent = false;
    loop {
        match UnixStream::connect(&path).await {
            Ok(stream) => {
                reported_absent = false;
                let (read_half, write_half) = stream.into_split();
                let (frames_tx, frames_rx) = mpsc::channel(REQUEST_QUEUE_DEPTH);
                let pending = Pending::default();
                shared
                    .set_connection(Some(RequestChannel {
                        frames: frames_tx,
                        pending: pending.clone(),
                    }))
                    .await;
                tracing::info!(path = %path.display(), "vision engine connected");

                // The reader and the re-arm run together: the re-arm's
                // subscribe requests need the reader to deliver their responses.
                // The re-arm then parks, so only the reader or a failed write
                // ends the select.
                let reader = read_loop(
                    read_half,
                    shared.frames.clone(),
                    shared.detections.clone(),
                    pending.clone(),
                );
                let writer = write_loop(write_half, frames_rx);
                let rearm = async {
                    shared.rearm(Push::Frames).await;
                    shared.rearm(Push::Detections).await;
                    std::future::pending::<()>().await
                };
                tokio::select! {
                    () = reader => {}
                    () = writer => {}
                    () = rearm => {}
                }

                // The queue closed with the writer, so no request can still
                // join: every caller left hears that the engine went away. An
                // arm waits for its answer holding a push lock, which
                // `set_connection` takes, so this comes first.
                pending.map().clear();
                shared.set_connection(None).await;
                tracing::warn!(
                    path = %path.display(),
                    "vision engine connection lost; reconnecting"
                );
            }
            Err(e) if !reported_absent => {
                reported_absent = true;
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "vision engine socket unavailable; retrying until it appears"
                );
            }
            Err(e) => {
                tracing::debug!(path = %path.display(), error = %e, "vision engine socket unavailable");
            }
        }
        tokio::time::sleep(interval).await;
    }
}

/// Write each queued request frame whole, until a write fails.
async fn write_loop(mut write_half: OwnedWriteHalf, mut frames: mpsc::Receiver<Vec<u8>>) {
    while let Some(frame) = frames.recv().await {
        if write_half.write_all(&frame).await.is_err() || write_half.flush().await.is_err() {
            break;
        }
    }
}

/// Drain the engine socket, routing each inbound envelope. `vision.deliver`
/// event envelopes carry a frame descriptor whose `descriptor` bytes are fanned
/// out on `frames`; every other envelope is a response and goes to the caller
/// `pending` lists under its `request_id`. A clean EOF or a malformed/oversized
/// header stops the loop. The fanouts stay open: subscribers resume on the next
/// connection.
///
/// A push whose fanout has no receivers is dropped without being decoded; see
/// [`peek_push_kind`].
pub(super) async fn read_loop(
    mut read_half: OwnedReadHalf,
    frames: broadcast::Sender<Vec<u8>>,
    detections: broadcast::Sender<Vec<u8>>,
    pending: Pending,
) {
    loop {
        let mut header = [0u8; HEADER_SIZE];
        if read_half.read_exact(&mut header).await.is_err() {
            break;
        }
        let len = match decode_len(header, PLUGIN_MAX_FRAME, true) {
            Ok(n) => n,
            Err(_) => break,
        };
        let mut body = vec![0u8; len];
        if read_half.read_exact(&mut body).await.is_err() {
            break;
        }
        // Nobody holds a receiver on the fanout this push would feed: drop it
        // before the decode. Arming is process-lifetime and there is no engine
        // `vision.unsubscribe_frames`, so one short-lived plugin that
        // subscribed once would otherwise leave the host decoding every
        // camera's descriptors at capture rate for the rest of the process,
        // allocating the payload twice per frame for a `send` that can only
        // return `Err`. The probe is skipped entirely while both fanouts have
        // subscribers, so the fully-subscribed path pays nothing for it.
        if frames.receiver_count() == 0 || detections.receiver_count() == 0 {
            match peek_push_kind(&body) {
                PushKind::Frame if frames.receiver_count() == 0 => continue,
                PushKind::Detection if detections.receiver_count() == 0 => continue,
                _ => {}
            }
        }
        let env = match Envelope::from_msgpack(&body) {
            Ok(env) => env,
            Err(_) => break,
        };
        if env.method == methods::DELIVER_FRAME {
            if let Some(descriptor) = frame_descriptor_bytes(&env.args) {
                // A send with no receivers returns Err; that is fine, the next
                // subscriber resumes at the tail.
                let _ = frames.send(descriptor);
            }
            continue;
        }
        if env.method == methods::DELIVER_DETECTION {
            if let Some(batch) = detection_batch_bytes(&env.args) {
                let _ = detections.send(batch);
            }
            continue;
        }
        let reply = match env.error {
            Some(msg) => Err(msg),
            None => Ok(env.args),
        };
        pending.resolve(&env.request_id, reply);
    }
}
