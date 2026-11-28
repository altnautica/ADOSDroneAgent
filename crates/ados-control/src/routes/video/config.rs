//! The `video.wfb` + `video.camera` config slices the config route projects.
//!
//! Both slices are read through `ados_config::schema::load_slice` into the types
//! the owning services run on (`ados_radio::config::WfbConfig`,
//! `ados_video::config::CameraConfig`), so the route reports exactly what the
//! radio and encoder would load. A malformed `config.yaml` is an error the route
//! reports as `configError`, never a set of defaults the node is not running.

use super::*;

use ados_radio::config::WfbConfig;
use ados_video::config::CameraConfig;

/// JSON pointer of the radio slice.
const WFB_POINTER: &str = "/video/wfb";
/// JSON pointer of the camera slice.
const CAMERA_POINTER: &str = "/video/camera";

/// The `video.wfb` + `video.camera` slices of the effective config.
#[derive(Debug, Clone)]
pub(crate) struct VideoConfig {
    pub(super) wfb: WfbConfig,
    pub(super) camera: CameraConfig,
}

impl VideoConfig {
    /// Load both slices from the config path (`ADOS_CONFIG`, default
    /// `/etc/ados/config.yaml`).
    pub(super) fn load() -> Result<Self, String> {
        let path =
            std::env::var("ADOS_CONFIG").unwrap_or_else(|_| crate::config::CONFIG_YAML.to_string());
        Self::load_from(Path::new(&path))
    }

    /// Load both slices from an explicit config path. An absent file is the
    /// schema defaults; an unreadable or malformed one is the error message.
    pub(crate) fn load_from(path: &Path) -> Result<Self, String> {
        Ok(Self {
            wfb: ados_config::schema::load_slice(path, WFB_POINTER)?,
            camera: ados_config::schema::load_slice(path, CAMERA_POINTER)?,
        })
    }

    /// The configured data-plane trio `(mcs_index, fec_k, fec_n)` from
    /// `video.wfb`.
    pub(crate) fn data_plane(&self) -> (i64, i64, i64) {
        let wfb = &self.wfb;
        (
            i64::from(wfb.mcs_index),
            i64::from(wfb.fec_k),
            i64::from(wfb.fec_n),
        )
    }
}

#[cfg(test)]
mod conform_tests {
    #[test]
    fn wfb_slice_conforms_to_the_schema() {
        ados_config::schema::assert_slice_conforms::<super::WfbConfig>(super::WFB_POINTER);
    }

    #[test]
    fn camera_slice_conforms_to_the_schema() {
        ados_config::schema::assert_slice_conforms::<super::CameraConfig>(super::CAMERA_POINTER);
    }
}
