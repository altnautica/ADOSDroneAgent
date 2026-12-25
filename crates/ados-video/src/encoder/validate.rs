//! What the command builder refuses before any argv is composed: malformed
//! sources and destinations, codecs and transforms no arm can produce.

use ados_config::camera_source::{check_network_url, is_network_url, redact_userinfo};

/// Error from the encoder command builder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncoderError {
    /// A source / output string is not one this pipeline can open. Any login in
    /// it is already redacted.
    InvalidSource {
        source: String,
        reason: &'static str,
    },
    /// The configured wire codec has no tuning arm, so it cannot be published
    /// without breaking the radio and browser legs. Only `h264` is accepted;
    /// the `Display` text carries the full reason.
    UnsupportedCodec(String),
    /// A `framebus://` source was given without the raw frame format the
    /// encoder must read it in.
    MissingFramebusFormat(String),
    /// A quarter-turn rotation on a CSI camera: `rpicam-vid` only turns an
    /// image by 0 or 180 degrees.
    UnsupportedRotation(u32),
}

impl std::fmt::Display for EncoderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EncoderError::InvalidSource { source, reason } => {
                write!(f, "Invalid video source {source:?}: {reason}.")
            }
            EncoderError::UnsupportedCodec(c) => write!(
                f,
                "Unsupported video codec {c:?}. Only \"h264\" is emitted with a \
                 bounded keyframe interval (-g) and in-band SPS/PPS before every \
                 IDR, and the radio leg frames every payload as RTP payload type \
                 96 (H.264, RFC 6184) against a fixed receiver SDP — so any other \
                 codec goes on air untuned and undecodable. Set \
                 video.camera.codec to \"h264\"."
            ),
            EncoderError::MissingFramebusFormat(s) => write!(
                f,
                "Frame-bus source {s:?} has no raw frame format; the camera's \
                 cameras[].format must reach the encoder."
            ),
            EncoderError::UnsupportedRotation(deg) => write!(
                f,
                "Unsupported rotation {deg} on a CSI camera: rpicam-vid only \
                 turns the image by 0 or 180 degrees. Set the camera's rotation \
                 to 0 or 180."
            ),
        }
    }
}

impl std::error::Error for EncoderError {}

fn invalid(source: &str, reason: &'static str) -> EncoderError {
    EncoderError::InvalidSource {
        source: redact_userinfo(source).into_owned(),
        reason,
    }
}

/// Check a camera source. A network camera is checked as a URL: it reaches
/// ffmpeg as one argv item, so a login, a query string or a percent escape in
/// it is fine. Everything else (a device path, a `framebus://<id>`, `-`) goes
/// through [`validate_path`].
pub(super) fn validate_source(source: &str) -> Result<&str, EncoderError> {
    if is_network_url(source) {
        return check_network_url(source)
            .map(|()| source)
            .map_err(|reason| invalid(source, reason));
    }
    if source.contains("://") && ados_config::cameras::framebus_camera_id(source).is_none() {
        return Err(invalid(source, "the URL scheme is not a camera source"));
    }
    validate_path(source)
}

/// Allowlist for device paths and outputs, which some arms splice into a shell
/// pipeline: alphanumeric, slashes, dots, hyphens, underscores, colons. `-`
/// (stdin/stdout) is allowed verbatim.
pub(super) fn validate_path(path: &str) -> Result<&str, EncoderError> {
    let ok = !path.is_empty()
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '.' | '-' | ':'));
    if ok {
        Ok(path)
    } else {
        Err(invalid(
            path,
            "only alphanumeric, slashes, dots, hyphens, underscores, and colons are allowed",
        ))
    }
}

/// The only wire codec this builder can produce a shippable stream for.
///
/// H.264 is not a preference here, it is the only value with a tuning arm.
/// `h265` / `hevc` / `mjpeg` parse clean out of `video.camera.codec`, but no
/// arm gives them a bounded GOP or in-band parameter sets, while the primary
/// leg's radio branch frames every payload as RTP payload type 96 — H.264 per
/// RFC 6184 — against a fixed receiver SDP, and the browser leg is pinned to an
/// H.264 profile. Nothing would decode on the ground while the pipeline still
/// reported `streaming`; refusing the build names the real cause instead.
///
/// Exactly one spelling is accepted. There is no `H264` alias: the `rpicam-vid`
/// arm passes this value verbatim to `--codec`, which only knows the lowercase
/// form.
pub(super) fn validate_codec(codec: &str) -> Result<(), EncoderError> {
    if codec == "h264" {
        Ok(())
    } else {
        Err(EncoderError::UnsupportedCodec(codec.to_string()))
    }
}
