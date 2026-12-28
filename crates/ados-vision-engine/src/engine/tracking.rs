//! Detection publishing and the per-camera trackers: the single-object lock
//! on the designated subject and the multi-object tracker that keeps an id on
//! every detection.

use ados_vision::mot::SearchArea;

use super::camera_tracks::CameraTracks;
use super::crop::{searched, CropPass};
use super::passes::Found;
use super::*;

impl VisionEngine {
    /// Publish a detection batch on `vision.detection`. A plugin-side model
    /// calls this; an engine-run flow calls it after [`Self::infer`]. On the
    /// simulator's clock a batch of a simulated frame goes out at its frame's
    /// sim time plus the modelled latency ([`crate::sim_pacing`]). Returns the
    /// subscriber count the batch reached or will reach (0 when none).
    pub fn publish_detection(&self, batch: DetectionBatch) -> usize {
        match self.sim_pacing.get() {
            Some(p) => p.publish(batch),
            None => self.detection_tx.send(batch).unwrap_or(0),
        }
    }

    /// Pace results on the simulator's clock; set once, at start.
    pub fn set_sim_pacing(&self, pacing: Arc<crate::sim_pacing::SimPacing>) {
        let _ = self.sim_pacing.set(pacing);
    }

    /// The pacing on the simulator's clock, when the node follows it.
    pub fn sim_pacing(&self) -> Option<Arc<crate::sim_pacing::SimPacing>> {
        self.sim_pacing.get().cloned()
    }

    /// Run the engine's logic on `clock` (ADOS time); set once, at start,
    /// before the engine is used. Unset, it runs on wall time.
    pub fn set_clock(&self, clock: ados_time::Clock) {
        if self.clock.set(clock).is_err() {
            tracing::warn!("vision_engine_clock_already_set");
        }
    }

    /// ADOS time, ms: what demand leases, model timing and the voxel map's
    /// freshness are judged on. Capture stamps and latency measurements stay
    /// on the host clock.
    pub fn now_ms(&self) -> u64 {
        self.clock.get_or_init(ados_time::Clock::wall).now_ms()
    }

    /// Where detection batches are broadcast (the pacing releases into it).
    pub fn detection_sender(&self) -> broadcast::Sender<DetectionBatch> {
        self.detection_tx.clone()
    }

    /// Convenience for the engine-run flow: infer then publish, building the
    /// batch from the frame descriptor and the model's id. First the camera's
    /// track is moved by the vehicle's turn since the previous batch's frame
    /// (see [`super::camera_motion`]), so everything below predicts from where
    /// the subject now appears. While the camera's tracker holds an
    /// operator-designated track, the batch runs the crop pass around the
    /// track's predicted box, and the whole frame only when its interval is up
    /// (see [`super::crop`]); otherwise it runs the whole frame. Boxes larger
    /// than the policy's `max_box_area_frac` of the frame are dropped first,
    /// whatever the backend. When the tracker is enabled, the detections pass
    /// through the camera's trackers, advanced by the frame's capture time:
    /// every tracked detection carries a stable `track_id` and its
    /// `track_state`, and the locked object its `lock_state` (see
    /// [`CameraTracks`]); the designated subject's world estimate then moves
    /// on to the frame (see [`super::subject`]). Embeddings are extracted
    /// once per frame, when the re-id tracker or a subscriber needs them, and
    /// put on the detections only for a subscriber. The batch's inference
    /// time is recorded as the detector's latency, and its stage times on the
    /// camera's status. When the detector fails, the trackers still step and
    /// what they hold is published ([`Self::publish_unanswered`]) before the
    /// error is returned. A YUV frame is converted to `rgb24` first, once for
    /// everything the batch reads its pixels for, unless the model itself
    /// reads another format.
    pub async fn infer_and_publish(
        &self,
        model_id: &str,
        desc: &FrameDescriptor,
        frame: &[u8],
    ) -> Result<DetectionBatch> {
        let ms_since =
            |ts_ns: u64| ados_protocol::framebus::mono_ns().saturating_sub(ts_ns) as f32 / 1e6;
        let mut times = super::batch_times::BatchTimes {
            frame_age_ms: ms_since(desc.ts_ns),
            ..Default::default()
        };
        let rgb = if self.reads_rgb24(model_id).await {
            self.to_rgb24(frame, desc.width, desc.height, desc.format)
        } else {
            None
        };
        let rgb_desc = rgb.as_ref().map(|_| FrameDescriptor {
            format: FrameFormat::Rgb24,
            ..desc.clone()
        });
        let desc = rgb_desc.as_ref().unwrap_or(desc);
        let frame = rgb.as_ref().map_or(frame, |r| r.pixels());
        self.move_track_with_camera(desc).await;
        let plan = self.plan_batch(model_id, desc).await;
        let looked = self
            .run_passes(model_id, desc, frame, &plan, &mut times)
            .await;
        let mut looked = match looked {
            Ok(looked) => looked,
            Err(e) => {
                self.publish_unanswered(model_id, desc, frame).await;
                return Err(e);
            }
        };
        let mut found = std::mem::take(&mut looked.found);
        for boxes in [&mut found.detections, &mut found.weak] {
            super::demand::drop_oversized_boxes(
                boxes,
                desc.width,
                desc.height,
                self.policy.max_box_area_frac,
            );
        }
        let track_start = std::time::Instant::now();
        let for_tracker = self.tracker_enabled && self.reid_enabled;
        let for_wire = self.embeddings_requested();
        let appearances = if for_tracker || for_wire {
            Some(
                self.extract_appearances(
                    frame,
                    desc.width,
                    desc.height,
                    desc.format,
                    &found.detections,
                )
                .await,
            )
        } else {
            None
        };
        if for_wire {
            if let Some(apps) = &appearances {
                embeddings::stamp_embeddings(&mut found.detections, apps);
            }
        }
        let detections = if self.tracker_enabled {
            let apps = if for_tracker { appearances } else { None };
            let (tracked, associated) = self.advance(desc, frame, found, apps, looked.only).await;
            if plan.subject.is_some() {
                self.note_crop_outcome(
                    &desc.camera_id,
                    times.crop_ms.is_some(),
                    looked.only.is_none(),
                    associated,
                );
            }
            tracked
        } else {
            found.detections
        };
        times.track_ms = track_start.elapsed().as_secs_f32() * 1000.0;
        let mut batch = self.detection_batch(model_id, desc, detections);
        batch.crop_window = looked.only.map(|c| c.window);
        if let Some(p) = self.sim_pacing.get() {
            p.observe_infer_ms(looked.infer_ms);
        }
        self.publish_detection(batch.clone());
        times.capture_to_publish_ms = ms_since(desc.ts_ns);
        let now_ms = self.now_ms() as i64;
        self.record_timing(model_id, looked.infer_ms, now_ms).await;
        self.note_batch(desc, &times);
        Ok(batch)
    }

    /// Advance `desc`'s camera's trackers on `found`, looked for in `only`'s
    /// window (`None`: the whole frame), and its designated subject's world
    /// estimate with them. Returns the batch to publish, and whether the lock
    /// measured its object on this frame.
    async fn advance(
        &self,
        desc: &FrameDescriptor,
        frame: &[u8],
        found: Found,
        appearances: Option<embeddings::FrameAppearances>,
        only: Option<&CropPass>,
    ) -> (Vec<Detection>, bool) {
        // The tracker steps on the frame clock: a simulated frame's sim
        // time, else its capture time.
        let ts = crate::sim_pacing::frame_clock_ns(desc).unwrap_or(desc.ts_ns);
        let pixels =
            (desc.format == FrameFormat::Rgb24).then_some((frame, desc.width, desc.height));
        let area = only.map(|c| {
            searched(
                &c.window,
                desc.width,
                desc.height,
                c.input.0,
                c.input.1,
                &c.class,
            )
        });
        let tracked = self
            .track(
                &desc.camera_id,
                found,
                appearances,
                pixels,
                Some(ts),
                area.as_ref(),
            )
            .await;
        let (designation, associated) = {
            let trackers = self.trackers.lock().await;
            let cam = trackers.get(&desc.camera_id);
            (
                cam.and_then(CameraTracks::designation),
                cam.is_some_and(|t| t.sot.coast_steps() == 0.0),
            )
        };
        self.update_subject(desc, &tracked, designation, ts);
        (tracked, associated)
    }

    /// The detector answered nothing for `desc`'s frame. While the camera
    /// tracks anything the trackers step on as over a frame that showed
    /// nobody, and the batch is published, so a lock whose detector failed
    /// reads as coasting and then lost instead of staying as it last was. Its
    /// `crop_window` is empty: nowhere was looked at.
    async fn publish_unanswered(&self, model_id: &str, desc: &FrameDescriptor, frame: &[u8]) {
        let tracking = self
            .trackers
            .lock()
            .await
            .get(&desc.camera_id)
            .is_some_and(CameraTracks::holds_any);
        if !tracking {
            return;
        }
        let (tracked, _) = self
            .advance(desc, frame, Found::default(), None, None)
            .await;
        let mut batch = self.detection_batch(model_id, desc, tracked);
        batch.crop_window = Some(ados_protocol::framebus::BoundingBox {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        });
        self.publish_detection(batch);
    }

    /// Run the camera's trackers over `detections` and return the batch to
    /// publish (see [`CameraTracks::stamp`]). With re-id on, the frame's
    /// embeddings are extracted first. The tests' entry to the tracker;
    /// `infer_and_publish` extracts once and calls [`Self::track`] itself.
    #[cfg(test)]
    pub(super) async fn apply_tracker(
        &self,
        camera_id: &str,
        detections: Vec<Detection>,
        frame: &[u8],
        width: u32,
        height: u32,
        format: FrameFormat,
    ) -> Vec<Detection> {
        let appearances = if self.reid_enabled {
            Some(
                self.extract_appearances(frame, width, height, format, &detections)
                    .await,
            )
        } else {
            None
        };
        let pixels = (format == FrameFormat::Rgb24).then_some((frame, width, height));
        let found = Found {
            detections,
            weak: Vec::new(),
        };
        self.track(camera_id, found, appearances, pixels, None, None)
            .await
    }

    /// The tracker step proper, on embeddings already extracted (or motion-only
    /// with `None`), advanced to the frame's capture time `ts_ns` (one step
    /// when `None`). The lock follows the published boxes; the multi-object
    /// tracker takes the weak ones too, and misses only the tracks in `area`
    /// (`None`: the whole frame was looked at). `pixels` is the `rgb24` frame
    /// (data, width, height) the multi-object tracker describes boxes from
    /// while it holds a designated subject. Extraction happens before the
    /// tracker lock is taken: it takes the accelerator lease + the model lock,
    /// and keeping the lock order accel→models, distinct from the tracker lock,
    /// avoids any nesting.
    async fn track(
        &self,
        camera_id: &str,
        found: Found,
        appearances: Option<embeddings::FrameAppearances>,
        pixels: Option<(&[u8], u32, u32)>,
        ts_ns: Option<u64>,
        area: Option<&SearchArea<'_>>,
    ) -> Vec<Detection> {
        let candidates: Vec<Candidate> = match appearances {
            Some(apps) => found
                .detections
                .iter()
                .cloned()
                .zip(apps.per_detection)
                .map(|(det, app)| match app {
                    Some(a) => Candidate::with_appearance(det, a),
                    None => Candidate::motion_only(det),
                })
                .collect(),
            None => found
                .detections
                .iter()
                .cloned()
                .map(Candidate::motion_only)
                .collect(),
        };
        let now_ms = self.now_ms();
        let mut trackers = self.trackers.lock().await;
        let cam = trackers
            .entry(camera_id.to_string())
            .or_insert_with(|| CameraTracks::new(self.tracker_cfg));
        let update = match ts_ns {
            Some(ts) => cam.sot.update_with_appearance_at(&candidates, ts),
            None => cam.sot.update_with_appearance(&candidates),
        };
        if update.measured && update.operator_designated {
            cam.note_measured(now_ms);
        }
        // The weak boxes follow the published ones, so an index into the batch
        // is the tracker's own.
        let published = found.detections.len();
        let mut boxes = found.detections;
        boxes.extend(found.weak);
        cam.update_mot(&boxes, pixels, ts_ns, area);
        boxes.truncate(published);
        cam.stamp(boxes, update)
    }
}

/// Intersection-over-union of two corner-form boxes.
pub(super) fn bbox_iou(
    a: &ados_protocol::framebus::BoundingBox,
    b: &ados_protocol::framebus::BoundingBox,
) -> f32 {
    let (ax2, ay2) = (a.x + a.width, a.y + a.height);
    let (bx2, by2) = (b.x + b.width, b.y + b.height);
    let iw = (ax2.min(bx2) - a.x.max(b.x)).max(0.0);
    let ih = (ay2.min(by2) - a.y.max(b.y)).max(0.0);
    let inter = iw * ih;
    if inter <= 0.0 {
        return 0.0;
    }
    let union = a.width * a.height + b.width * b.height - inter;
    if union > 0.0 {
        inter / union
    } else {
        0.0
    }
}
