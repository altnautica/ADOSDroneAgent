//! The per-camera frame rings: how they are sized, and writing and reading
//! frames through them.

use ados_protocol::framebus::{FrameDescriptor, FrameFormat};
use anyhow::{anyhow, Result};

use super::VisionEngine;
use crate::ring::{FrameTiming, RingWriter};

/// One camera's published surface: the ring writer it writes frames into, and
/// the descriptor of the frame each slot holds.
pub(super) struct CameraRing {
    pub(super) writer: RingWriter,
    published: Vec<Option<FrameDescriptor>>,
}

/// How a camera ring is sized.
///
/// Two independent bounds, deliberately separate: `slot_count` is the recycling
/// depth an operator asks for, and `budget_bytes` is the ceiling on what one
/// ring may occupy in `/dev/shm`. The depth alone cannot bound the memory,
/// because the slot size is decided at runtime by the camera's frame size — the
/// engine reduces the depth to fit the budget, and refuses the camera outright
/// when a single frame cannot fit.
#[derive(Debug, Clone, Copy)]
pub struct RingSizing {
    pub slot_count: u32,
    pub budget_bytes: usize,
}

impl RingSizing {
    pub fn new(slot_count: u32, budget_bytes: usize) -> Self {
        Self {
            slot_count,
            budget_bytes,
        }
    }
}

/// A bare depth carries the default budget, so a caller that has no opinion on
/// the memory ceiling still gets one.
impl From<u32> for RingSizing {
    fn from(slot_count: u32) -> Self {
        Self::new(slot_count, crate::ring::DEFAULT_RING_BUDGET_BYTES)
    }
}

impl VisionEngine {
    /// Ensure a ring exists for `camera_id`, sized for `width` x `height` in
    /// `format`. Re-sizes (recreates) the ring when a larger frame arrives.
    ///
    /// The depth is the configured one only while it fits the ring's byte
    /// budget: the slot size is not known until a frame arrives, so a depth
    /// that is fine for a 480p tap is gigabytes at 4K. Over budget the depth is
    /// reduced (a shallower ring still streams; an exhausted `/dev/shm` takes
    /// the box down), and a frame too large to hold two of is refused outright.
    async fn ensure_ring(
        &self,
        camera_id: &str,
        width: u32,
        height: u32,
        format: FrameFormat,
    ) -> Result<()> {
        let needed = format.frame_bytes(width, height) as u32;
        let mut cams = self.cameras.lock().await;
        let recreate = match cams.get(camera_id) {
            Some(cr) => cr.writer.layout().slot_bytes < needed,
            None => true,
        };
        if recreate {
            let budget = self.sizing.budget_bytes;
            let slots = crate::ring::fit_slot_count(self.sizing.slot_count, needed, budget)
                .ok_or_else(|| {
                    anyhow!(
                        "ring for {camera_id}: a {needed}-byte frame does not fit \
                         {} slots in the {budget}-byte budget",
                        crate::ring::MIN_SLOT_COUNT
                    )
                })?;
            if slots < self.sizing.slot_count {
                tracing::warn!(
                    camera = camera_id,
                    requested = self.sizing.slot_count,
                    slots,
                    frame_bytes = needed,
                    budget_bytes = budget,
                    "ring depth reduced to fit the shared-memory budget"
                );
            }
            let layout =
                ados_protocol::framebus::RingLayout::for_frame(slots, width, height, format);
            // Retire the outgrown ring before creating its replacement. Both
            // open the same path, and the old writer's drop unlinks it: dropped
            // after, it would unlink the replacement's name, leaving a ring no
            // consumer can map. Dropped first, the name names a new file, which
            // a consumer holding the old mapping detects and remaps.
            cams.remove(camera_id);
            let shm_name = format!("{}{camera_id}", crate::ring::RING_NAME_PREFIX);
            let writer = RingWriter::open_or_create(&shm_name, layout, budget)
                .map_err(|e| anyhow!("ring open for {camera_id}: {e}"))?;
            let published = vec![None; slots as usize];
            cams.insert(camera_id.to_string(), CameraRing { writer, published });
        }
        Ok(())
    }

    /// Write one captured frame into the camera's ring and publish its
    /// descriptor, stamped with the camera's configured mount, on
    /// `vision.frame`. Returns the descriptor.
    #[allow(clippy::too_many_arguments)]
    pub async fn publish_frame(
        &self,
        camera_id: &str,
        frame_id: u64,
        timing: FrameTiming,
        width: u32,
        height: u32,
        format: FrameFormat,
        data: &[u8],
    ) -> Result<FrameDescriptor> {
        self.ensure_ring(camera_id, width, height, format).await?;
        let mount = self.camera_mount(camera_id);
        let desc = {
            let mut cams = self.cameras.lock().await;
            let cr = cams
                .get_mut(camera_id)
                .ok_or_else(|| anyhow!("ring vanished for {camera_id}"))?;
            let mut desc = cr
                .writer
                .write_frame(camera_id, frame_id, timing, width, height, format, data)
                .map_err(|e| anyhow!("write frame for {camera_id}: {e}"))?;
            desc.hfov_deg = mount.fov_deg;
            desc.mount_pitch_deg = mount.mount_pitch_deg;
            cr.published[desc.slot as usize] = Some(desc.clone());
            desc
        };
        // A send error just means no subscribers; that is fine.
        let _ = self.frame_tx.send(desc.clone());
        Ok(desc)
    }

    /// Read the pixels a descriptor this engine published names into `out`, out
    /// of the camera's ring through the per-slot seqlock. The engine writes the
    /// ring, so it reads its own region rather than mapping the file. Errors when
    /// the camera has no ring, the descriptor names a ring other than the
    /// camera's current one, or the slot has been recycled since.
    pub async fn read_frame_into(&self, desc: &FrameDescriptor, out: &mut Vec<u8>) -> Result<()> {
        let cams = self.cameras.lock().await;
        let cr = cams
            .get(&desc.camera_id)
            .ok_or_else(|| anyhow!("no frame ring for camera {}", desc.camera_id))?;
        if cr.writer.shm_name() != desc.shm_name {
            return Err(anyhow!(
                "ring {} is not camera {}'s ring",
                desc.shm_name,
                desc.camera_id
            ));
        }
        cr.writer
            .read_frame_into(desc.slot, desc.seq, out)
            .map_err(|e| anyhow!("ring read: {e}"))?
            .map(|_| ())
            .ok_or_else(|| {
                anyhow!(
                    "ring slot {} no longer holds seq {} (torn/stale)",
                    desc.slot,
                    desc.seq
                )
            })
    }

    /// Read the frame `camera_id`, `slot` and `seq` name into `out`, and return
    /// the descriptor it was published with. Errors when the camera has no ring
    /// or the slot no longer holds that frame. For a caller whose word on the
    /// frame's size and format is not taken.
    pub async fn read_published_frame(
        &self,
        camera_id: &str,
        slot: u32,
        seq: u64,
        out: &mut Vec<u8>,
    ) -> Result<FrameDescriptor> {
        let desc = {
            let cams = self.cameras.lock().await;
            let cr = cams
                .get(camera_id)
                .ok_or_else(|| anyhow!("no frame ring for camera {camera_id}"))?;
            cr.published
                .get(slot as usize)
                .and_then(Option::as_ref)
                .filter(|d| d.seq == seq)
                .cloned()
                .ok_or_else(|| anyhow!("ring slot {slot} no longer holds seq {seq} (torn/stale)"))?
        };
        out.reserve(desc.byte_len as usize);
        self.read_frame_into(&desc, out).await?;
        Ok(desc)
    }

    /// Whether `camera_id` has a frame ring, i.e. the engine captures it.
    pub async fn has_ring(&self, camera_id: &str) -> bool {
        self.cameras.lock().await.contains_key(camera_id)
    }
}
