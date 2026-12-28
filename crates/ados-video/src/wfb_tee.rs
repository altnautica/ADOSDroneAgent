//! WFB radio fan-out tap: the FALLBACK `ffmpeg` subprocess that copies the
//! local mediamtx RTSP stream into RTP datagrams on UDP 5600 for the wfb-ng
//! radio TX process.
//!
//! On the `ffmpeg` encoder family the encoder emits those RTP datagrams itself
//! (a second branch of one `-f tee` output on the same encode), so this tap is
//! not spawned at all there; it remains the path for the two encoders that
//! publish through a `bash -c` pipeline, `rpicam-vid` and `gst-launch-1.0`,
//! and for a dual-encode drone, whose radio carries `main` or `grid` depending
//! on the radio's tier: moving a tap from one path to the other restarts no
//! encoder. While a ground station pulls `grid` over its hotspot, the tap passes
//! on only a keyframe every other second of it ([`RadioFeed::keyframes`]).
//! See [`spawn_wfb_tee`] and [`cmd_emits_wfb_rtp`].
//!
//! The wfb-ng TX subprocess (`wfb_tx -u 5600 ...`) listens on UDP
//! 127.0.0.1:5600 for self-contained datagrams to encapsulate as 802.11 frames
//! with FEC. Each UDP datagram going in must survive single-packet loss on its
//! own, so the encoded H.264 is wrapped in RTP (RFC 6184) first: a lost RTP
//! packet costs at most one NAL fragment instead of corrupting the byte stream
//! to the next start code. The receiver wraps with `rtph264depay` against the
//! SDP at [`WFB_VIDEO_SDP`]. `pkt_size` keeps each datagram under the 802.11
//! MTU after wfb-ng overhead. The encoder's own fan-out branch uses the same
//! payload type, SSRC and packet size, so the receiver sees one contract.
//!
//! This module is the leaf the orchestrator drives. It provides:
//! - a pure [`wfb_tee_args`] arg-vector builder (parity-critical: a single
//!   wrong ffmpeg flag re-introduces ~1.2 s of mux latency or breaks codec
//!   discovery on the input);
//! - a [`spawn_wfb_tee`] helper that runs that command through
//!   [`crate::process::ManagedProcess`] (the setpgid/killpg owner — no second
//!   spawner);
//! - the output-progress watchdog primitives in [`progress`].

use std::time::Duration;

use crate::process::ManagedProcess;

pub mod progress;

/// Local UDP host the wfb-ng radio reads from on the air side.
pub const WFB_TEE_HOST: &str = "127.0.0.1";
/// Local UDP port the wfb-ng `wfb_tx -u 5600` process listens on.
pub const WFB_TEE_PORT: u16 = 5600;
/// RTP `pkt_size` — keeps each datagram under the 802.11 MTU after wfb-ng FEC.
pub const WFB_TEE_PKT_SIZE: u16 = 1316;
/// RTP payload type for H.264 (RFC 6184 dynamic PT).
pub const WFB_TEE_PAYLOAD_TYPE: u8 = 96;
/// RTP SSRC pinned so the receiver's depay can lock without renegotiation.
pub const WFB_TEE_SSRC: &str = "0xCAFE";

/// Receiver-side SDP describing the RTP stream wfb-ng delivers.
pub const WFB_VIDEO_SDP: &str = "/etc/ados/wfb/video.sdp";

/// The seconds between two frames a thinned tap passes on. A keyframe of the
/// `grid` tier is some 15 KB, so one every other second is about what the
/// `thumb` tier costs.
const THINNED_EVERY_S: u32 = 2;

/// What the tap reads and how much of it goes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RadioFeed {
    /// The media path.
    pub path: &'static str,
    /// Pass on keyframes alone, at least this many frames apart.
    keyframe_every: Option<u32>,
}

impl RadioFeed {
    /// Everything `path` carries.
    pub fn whole(path: &'static str) -> Self {
        Self {
            path,
            keyframe_every: None,
        }
    }

    /// A keyframe every [`THINNED_EVERY_S`] seconds of `path`, which runs at
    /// `fps`.
    pub fn keyframes(path: &'static str, fps: u32) -> Self {
        Self {
            path,
            keyframe_every: Some(fps * THINNED_EVERY_S),
        }
    }

    pub fn is_thinned(&self) -> bool {
        self.keyframe_every.is_some()
    }

    /// The bitstream filter that drops the rest: it keeps the first keyframe,
    /// and each one far enough behind the last it kept, whose frame number it
    /// remembers in its register 0.
    fn filter(&self) -> Option<String> {
        self.keyframe_every.map(|frames| {
            format!("noise=drop=if(key*(not(n)+gte(n-ld(0)\\,{frames}))\\,st(0\\,n)*0\\,1)")
        })
    }
}

/// Whether this node's `ffmpeg` has the filter a thinned tap needs. It came with
/// `ffmpeg` 5.0; without it the tap passes everything on.
pub async fn can_thin() -> bool {
    let help = ados_proc::Cmd::new("ffmpeg")
        .args(["-hide_banner", "-h", "bsf=noise"])
        .run(Duration::from_secs(5))
        .await;
    let can = help.success() && help.stdout().contains("-drop ");
    if !can {
        tracing::warn!("wfb_tee_cannot_thin: the radio carries the whole grid stream");
    }
    can
}

/// Build the exact `ffmpeg` arg vector for the RTSP → RTP tap.
///
/// Returns the program (`ffmpeg`) followed by its arguments. The flags are
/// byte-for-byte fixed:
/// - `-fflags nobuffer -flags low_delay` keep the input demuxer from buffering;
/// - `-rtsp_transport tcp` pulls the local stream over TCP (no UDP frag of
///   large keyframe NALs on the loopback);
/// - `-c:v copy` re-muxes without re-encoding (the SEI splice already happened
///   upstream of mediamtx);
/// - `-f rtp -payload_type 96 -ssrc 0xCAFE` emit the RTP wrapping;
/// - `-muxdelay 0 -muxpreload 0 -flush_packets 1` strip the RTP muxer's default
///   ~0.7 s mux delay + ~0.5 s preload + output-side packet aggregation;
/// - `-progress pipe:2` forces the periodic status report to stderr as plain
///   `key=value` lines once per second so the watchdog has a token to count
///   (ffmpeg suppresses the status line entirely when stderr is not a tty).
///
/// `-max_delay 0` is deliberately ABSENT here: on the input ffmpeg it breaks
/// codec discovery (same root cause as the mediamtx ingest sidecar).
/// - `-bsf:v noise=drop=…` is there only on a thinned tap ([`RadioFeed`]).
pub fn wfb_tee_args(rtsp_in: &str, rtp_out: &str, feed: RadioFeed) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-fflags".into(),
        "nobuffer".into(),
        "-flags".into(),
        "low_delay".into(),
        "-rtsp_transport".into(),
        "tcp".into(),
        "-i".into(),
        rtsp_in.to_string(),
        "-c:v".into(),
        "copy".into(),
    ];
    if let Some(filter) = feed.filter() {
        args.extend(["-bsf:v".into(), filter]);
    }
    args.extend([
        "-f".into(),
        "rtp".into(),
        "-payload_type".into(),
        WFB_TEE_PAYLOAD_TYPE.to_string(),
        "-ssrc".into(),
        WFB_TEE_SSRC.to_string(),
        "-muxdelay".into(),
        "0".into(),
        "-muxpreload".into(),
        "0".into(),
        "-flush_packets".into(),
        "1".into(),
        "-progress".into(),
        "pipe:2".into(),
        rtp_out.to_string(),
    ]);
    args
}

/// The local mediamtx RTSP source URL of the media path the tap reads from.
pub fn local_rtsp_url(rtsp_port: u16, path: &str) -> String {
    format!("rtsp://localhost:{rtsp_port}/{path}")
}

/// The RTP destination URL the tap writes to (UDP 5600, sized per the 802.11
/// MTU).
pub fn rtp_destination_url() -> String {
    format!("rtp://{WFB_TEE_HOST}:{WFB_TEE_PORT}?pkt_size={WFB_TEE_PKT_SIZE}")
}

/// Spawn the wfb_tee ffmpeg through [`ManagedProcess`] (setpgid/killpg owner).
///
/// The orphan sweep + UDP-5600-contention defence is the caller's job before
/// the (re)spawn: call [`crate::process::kill_orphans`] with a pattern matching
/// the RTP destination so a stale ffmpeg from a prior crashed run cannot fight
/// the fresh one for the socket. This helper composes the source/destination
/// URLs and the arg vector and hands them to the shared spawner.
///
/// # Where it runs
///
/// This whole ffmpeg is a pure re-read hop: it pulls the already-encoded RTSP
/// `/main` back out of mediamtx and re-mounts it as RTP on UDP 5600, so every
/// radio packet crossed an extra RTSP demux, an extra RTP mux and an extra
/// process boundary (~10-30 ms on a loaded SBC, plus a fourth ffmpeg's CPU and
/// RSS and its own restart ladder).
///
/// The `ffmpeg` encoder family emits that RTP copy itself, as a second
/// branch of one `-f tee` output on the SAME encode
/// ([`crate::encoder::build_ffmpeg_command`] with
/// [`crate::encoder::EncoderParams::rtp_fanout`]), and the orchestrator does
/// not spawn this tap at all on that path — see
/// [`crate::encoder`]'s `tee_spec` for the branch flags and
/// [`cmd_emits_wfb_rtp`] for how the orchestrator decides.
///
/// It stays for the two encoders that publish through a `bash -c` pipeline —
/// `rpicam-vid` (CSI) and `gst-launch-1.0` — where the publish stage is a shell
/// string rather than an argv the builder can extend with a mapped second
/// output. It is also what a dual-encode drone uses: `feed` names `main` while the
/// radio's tier is `main` and `grid` below that, and an encoder that emitted the RTP
/// itself would have to restart to stop doing so.
pub fn spawn_wfb_tee(rtsp_port: u16, feed: RadioFeed) -> std::io::Result<ManagedProcess> {
    let rtsp_in = local_rtsp_url(rtsp_port, feed.path);
    let rtp_out = rtp_destination_url();
    let args = wfb_tee_args(&rtsp_in, &rtp_out, feed);
    ManagedProcess::spawn("wfb_tee", "ffmpeg", &args)
}

/// True when `cmd` is an encoder argv that already emits the wfb RTP copy
/// itself, so this module's separate tap must NOT be spawned.
///
/// Read off the built argv rather than re-derived from config, so the decision
/// cannot drift from what the encoder is actually running: the encoder-kind
/// override, the software fallback and the vision-tap splice all change which
/// form the builder emits.
///
/// The same fact also disarms the RTP orphan sweep: [`orphan_pattern`] matches
/// any process whose command line targets UDP 5600, and with the fan-out in
/// force that includes the live encoder — sweeping it would SIGKILL the encoder
/// the sweep is supposed to protect.
pub fn cmd_emits_wfb_rtp(cmd: &[String]) -> bool {
    let marker = orphan_pattern();
    cmd.iter().any(|token| token.contains(&marker))
}

/// The pattern [`crate::process::kill_orphans`] sweeps before a (re)spawn: any
/// stray ffmpeg whose command line targets the wfb RTP destination.
pub fn orphan_pattern() -> String {
    format!("rtp://{WFB_TEE_HOST}:{WFB_TEE_PORT}")
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- arg-vector parity ---------------------------------------------

    #[test]
    fn wfb_tee_args_byte_parity() {
        let rtsp_in = local_rtsp_url(8554, "main");
        let rtp_out = rtp_destination_url();
        assert_eq!(rtsp_in, "rtsp://localhost:8554/main");
        assert_eq!(rtp_out, "rtp://127.0.0.1:5600?pkt_size=1316");

        let got = wfb_tee_args(&rtsp_in, &rtp_out, RadioFeed::whole("main"));
        // Hand-written expected vector, each token verified against
        // pipeline/wfb_tee.py:206-220 + pipeline/constants.py. `-max_delay 0`
        // is intentionally absent (it breaks input codec discovery).
        let expected: Vec<String> = [
            "-fflags",
            "nobuffer",
            "-flags",
            "low_delay",
            "-rtsp_transport",
            "tcp",
            "-i",
            "rtsp://localhost:8554/main",
            "-c:v",
            "copy",
            "-f",
            "rtp",
            "-payload_type",
            "96",
            "-ssrc",
            "0xCAFE",
            "-muxdelay",
            "0",
            "-muxpreload",
            "0",
            "-flush_packets",
            "1",
            "-progress",
            "pipe:2",
            "rtp://127.0.0.1:5600?pkt_size=1316",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn a_thinned_tap_keeps_a_keyframe_every_other_second() {
        let feed = RadioFeed::keyframes("grid", 15);
        assert!(feed.is_thinned());
        let got = wfb_tee_args("in", "out", feed);
        let at = got.iter().position(|a| a == "-bsf:v").unwrap();
        assert_eq!(
            got[at + 1],
            r"noise=drop=if(key*(not(n)+gte(n-ld(0)\,30))\,st(0\,n)*0\,1)"
        );
        assert_eq!(got[at + 2], "-f", "an output option, ahead of the muxer");
    }

    #[test]
    fn no_max_delay_flag_present() {
        let got = wfb_tee_args(
            "rtsp://localhost:8554/main",
            "rtp://127.0.0.1:5600",
            RadioFeed::whole("main"),
        );
        assert!(
            !got.iter().any(|t| t == "-max_delay"),
            "-max_delay is forbidden on the wfb_tee input ffmpeg"
        );
    }
}
