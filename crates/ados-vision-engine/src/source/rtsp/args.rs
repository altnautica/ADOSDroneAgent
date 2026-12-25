//! The demuxer's and the decoder's `ffmpeg` arguments.

use super::RtspSettings;

/// How the demuxer probes the stream before it starts copying.
///
/// ffmpeg's default probe reads the stream for seconds to estimate a frame
/// rate the copy never uses: a demuxer took 2.2-3.1 s to its first decoded
/// frame, measured against a live 15 fps stream with a 1 s GOP, of which at
/// most one GOP is the wait for a keyframe. The open that follows a source
/// outage pays all of it before the first frame returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemuxProbe {
    /// Start on the first packet (0.3-1.1 s to the first frame on the same
    /// stream). Needs the parameter sets in the SDP (`sprop-parameter-sets`),
    /// which give the stream's size up front; without them the demuxer fails
    /// at once with "dimensions not set".
    Quick,
    /// Read until the stream's own parameter sets arrive, skipping only the
    /// frame-rate estimate (1.2-2.1 s), for a stream that carries them in-band
    /// only.
    Full,
}

/// The demuxer's arguments: the stream at `url` over RTSP-over-TCP, probed as
/// `probe` says, its H.264 copied to stdout as Annex-B.
///
/// `dump_extra=freq=keyframe` writes the stream's parameter sets (SPS and PPS)
/// in-band before every keyframe. An RTSP stream may carry them only in its
/// SDP (`sprop-parameter-sets`): an encoder that writes global headers does
/// that, and a server that forwards its RTP packets as sent keeps it so. The
/// demuxer holds them as extradata, which `-c:v copy -f h264` never writes
/// (`h264_mp4toannexb` passes Annex-B input through), so the decoder on the
/// pipe would see only slices that name a PPS it never got, and decode
/// nothing.
pub fn demuxer_args(url: &str, probe: DemuxProbe) -> Vec<String> {
    let probe_args: &[&str] = match probe {
        DemuxProbe::Quick => &["-probesize", "32", "-analyzeduration", "0"],
        DemuxProbe::Full => &["-fpsprobesize", "0"],
    };
    let input = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-rtsp_transport",
        "tcp",
        "-fflags",
        "nobuffer",
        "-flags",
        "low_delay",
    ];
    let output = [
        "-i",
        url,
        "-map",
        "0:v:0",
        "-c:v",
        "copy",
        "-bsf:v",
        "h264_mp4toannexb,dump_extra=freq=keyframe",
        "-f",
        "h264",
        "-",
    ];
    input
        .iter()
        .chain(probe_args)
        .chain(output.iter())
        .map(|a| a.to_string())
        .collect()
}

/// The decoder's arguments: Annex-B H.264 on stdin, raw `settings.format`
/// frames on stdout, one out per picture in. No `-fflags nobuffer`: with it
/// ffmpeg discards the packets it reads while probing the stream (the first
/// tens of pictures), so every decoded frame would pair with an identity that
/// many pictures older. A 32-byte probe keeps the start-up delay as short.
///
/// A picture that is not the shape `settings` states is padded or cropped top
/// and bottom, never stretched ([`ados_protocol::tap::square_pixel_filter`]).
///
/// `-threads` (decode) and `-filter_threads` (the scale) hold the process to
/// `settings.decode_threads` threads; ffmpeg's default is one per core, which
/// a companion board's flight stack cannot spare.
pub fn decoder_args(settings: &RtspSettings) -> Vec<String> {
    let scale = ados_protocol::tap::square_pixel_filter(settings.width, settings.height);
    let threads = settings.decode_threads.to_string();
    [
        "-hide_banner",
        "-loglevel",
        "error",
        "-threads",
        &threads,
        "-filter_threads",
        &threads,
        "-probesize",
        "32",
        "-flags",
        "low_delay",
        "-f",
        "h264",
        "-i",
        "-",
        "-an",
        "-fps_mode",
        "passthrough",
        "-vf",
        &scale,
        "-pix_fmt",
        settings.format.ffmpeg_pix_fmt(),
        "-f",
        "rawvideo",
        "-",
    ]
    .iter()
    .map(|a| a.to_string())
    .collect()
}
