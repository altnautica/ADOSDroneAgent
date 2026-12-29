//! The `mediamtx` process manager: config writes, start/stop, per-path API queries.

use std::path::{Path, PathBuf};

use super::access::{lan_readers, with_credentials};
use super::*;
use crate::process::ManagedProcess;
use ados_protocol::mediamtx_api::{get_json, post, ApiKey, API_KEY_FILE};
use ados_protocol::rtsp_read::RtspReadKey;
use ados_protocol::sidecar::write_atomic;

/// Mode of the rendered config: it carries the server's passwords.
const CONFIG_MODE: u32 = 0o600;

/// An owned snapshot of everything a config render needs, so the whole blocking
/// sequence (routing-table probe, `/sys/class/net` walk) runs on the blocking
/// pool without borrowing the manager.
struct ConfigRenderJob {
    profile: MediamtxProfile,
    api_port: u16,
    rtsp_port: u16,
    webrtc_port: u16,
    hls_port: u16,
    playback_port: u16,
    recording: RecordingParams,
    streams: Vec<(String, String)>,
    /// `None` ⇒ detect at render time; `Some` ⇒ use these verbatim.
    lan_ips: Option<Vec<String>>,
}

impl ConfigRenderJob {
    fn render(self, credentials: &Credentials) -> String {
        let lan_ips = self.lan_ips.unwrap_or_else(detect_lan_ips);
        mediamtx_config_yaml(&ConfigParams {
            profile: self.profile,
            credentials,
            api_port: self.api_port,
            rtsp_port: self.rtsp_port,
            webrtc_port: self.webrtc_port,
            hls_port: self.hls_port,
            playback_port: self.playback_port,
            lan_ips: &lan_ips,
            streams: &self.streams,
            recording: self.recording,
            // The air-side manager serves a drone's own video pipeline, whose
            // consumers are on this box or on the LAN by design; only the
            // ground media server has a loopback-only form.
            loopback_only: false,
        })
    }
}

/// Manages a `mediamtx` subprocess for WebRTC/RTSP/HLS streaming.
pub struct MediamtxManager {
    profile: MediamtxProfile,
    api_port: u16,
    rtsp_port: u16,
    webrtc_port: u16,
    hls_port: u16,
    playback_port: u16,
    recording: RecordingParams,
    config_path: PathBuf,
    /// Where the control-API key is published for the other readers.
    api_key_path: PathBuf,
    /// The pairing file the LAN RTSP password is derived from. `None` (tests)
    /// serves RTSP to this machine alone.
    pairing_json: Option<PathBuf>,
    /// The passwords in the config last written, until [`Self::stop`].
    credentials: Option<Credentials>,
    /// The LAN RTSP password changed: sessions opened with the old one are to
    /// be closed once mediamtx has reloaded.
    evict_lan_readers: bool,
    process: Option<ManagedProcess>,
    /// The program and its leading arguments; the config path is appended.
    command: Vec<String>,
}

impl MediamtxManager {
    /// Construct for the air profile with the default ports and a config path
    /// under `config_dir` (e.g. a temp dir). The config file is written by
    /// [`Self::write_config`], with the control-API key published beside it
    /// unless [`Self::set_api_key_path`] names another place.
    pub fn new(config_dir: &Path) -> Self {
        Self::for_profile(MediamtxProfile::Air, config_dir)
    }

    /// Construct for an explicit profile.
    pub fn for_profile(profile: MediamtxProfile, config_dir: &Path) -> Self {
        Self {
            profile,
            api_port: DEFAULT_API_PORT,
            rtsp_port: DEFAULT_RTSP_PORT,
            webrtc_port: DEFAULT_WEBRTC_PORT,
            hls_port: DEFAULT_HLS_PORT,
            playback_port: DEFAULT_PLAYBACK_PORT,
            recording: RecordingParams::default(),
            config_path: config_dir.join("mediamtx.yml"),
            api_key_path: config_dir.join(API_KEY_FILE),
            pairing_json: None,
            credentials: None,
            evict_lan_readers: false,
            process: None,
            command: vec!["mediamtx".to_string()],
        }
    }

    /// Override the ports (tests / non-default deployments).
    pub fn with_ports(mut self, api: u16, rtsp: u16, webrtc: u16, hls: u16) -> Self {
        self.api_port = api;
        self.rtsp_port = rtsp;
        self.webrtc_port = webrtc;
        self.hls_port = hls;
        self
    }

    /// Set the recording knobs the rendered `pathDefaults` block carries.
    pub fn with_recording(mut self, recording: RecordingParams) -> Self {
        self.recording = recording;
        self
    }

    /// Publish the control-API key at `path`. A service sets
    /// [`ados_protocol::mediamtx_api::key_path`], where the status readers look.
    pub fn set_api_key_path(&mut self, path: PathBuf) {
        self.api_key_path = path;
    }

    /// Serve RTSP to the LAN with the password derived from the pairing at
    /// `path`, while the node is paired.
    pub fn set_pairing_json(&mut self, path: PathBuf) {
        self.pairing_json = Some(path);
    }

    /// Hold `key` as if a config carrying it had been written (tests only).
    #[cfg(test)]
    pub(crate) fn with_api_key(mut self, key: ApiKey) -> Self {
        self.credentials = Some(Credentials {
            api: key,
            rtsp_read: None,
        });
        self
    }

    /// Start `command` in place of mediamtx (tests only).
    #[cfg(all(test, unix))]
    pub(crate) fn with_command(mut self, command: &[&str]) -> Self {
        self.command = command.iter().map(|s| s.to_string()).collect();
        self
    }

    pub fn rtsp_port(&self) -> u16 {
        self.rtsp_port
    }
    pub fn webrtc_port(&self) -> u16 {
        self.webrtc_port
    }
    pub fn api_port(&self) -> u16 {
        self.api_port
    }
    pub fn playback_port(&self) -> u16 {
        self.playback_port
    }
    pub fn config_path(&self) -> &Path {
        &self.config_path
    }
    pub fn recording(&self) -> &RecordingParams {
        &self.recording
    }

    /// Render the config for `streams` and write it, off the async runtime.
    ///
    /// Every step here is blocking and none of it belongs on a reactor worker:
    /// [`detect_lan_ips`] opens a UDP socket and reads the routing table,
    /// [`physical_lan_interfaces`] walks `/sys/class/net`, and the render ends in
    /// a synchronous `create_dir_all` + `write`. This is reached from
    /// `start_stream`, so doing it inline stalls a worker that other video
    /// routes and watchdog ticks share. `spawn_blocking` moves the whole
    /// sequence to the blocking pool where a slow `/sys` read costs nothing but
    /// its own thread.
    pub async fn write_config(&mut self, streams: &[(String, String)]) -> std::io::Result<()> {
        let job = self.render_inputs(streams.to_vec());
        self.write_rendered(move |credentials| job.render(credentials))
            .await
    }

    /// Render + write with the LAN IPs supplied, off the async runtime (keeps
    /// the I/O path testable without a live network).
    pub async fn write_config_with_ips(
        &mut self,
        streams: &[(String, String)],
        lan_ips: &[String],
    ) -> std::io::Result<()> {
        let mut job = self.render_inputs(streams.to_vec());
        job.lan_ips = Some(lan_ips.to_vec());
        self.write_rendered(move |credentials| job.render(credentials))
            .await
    }

    /// Write the config `render` produces for this start's passwords, and
    /// publish the control-API key. Both files are owner-only.
    ///
    /// Each start gets a fresh API key. A mediamtx that is already running keeps
    /// its own: it reloads a changed config file, and a new key would lock out
    /// a reader between the two writes for nothing.
    pub async fn write_rendered<F>(&mut self, render: F) -> std::io::Result<()>
    where
        F: FnOnce(&Credentials) -> String + Send + 'static,
    {
        let (api, held_read) = match self.credentials.take() {
            Some(held) if self.is_running() => (held.api, held.rtsp_read),
            _ => (ApiKey::generate()?, None),
        };
        let config_path = self.config_path.clone();
        let api_key_path = self.api_key_path.clone();
        let pairing_json = self.pairing_json.clone();
        let written = tokio::task::spawn_blocking(move || {
            let credentials = Credentials {
                api,
                rtsp_read: pairing_json.as_deref().and_then(RtspReadKey::load),
            };
            let result = write_atomic(&config_path, render(&credentials).as_bytes(), CONFIG_MODE)
                .and_then(|()| credentials.api.store(&api_key_path));
            (credentials, result)
        });
        let (credentials, result) = written.await.map_err(std::io::Error::other)?;
        if held_read.is_some() && held_read != credentials.rtsp_read {
            self.evict_lan_readers = true;
        }
        self.credentials = Some(credentials);
        result
    }

    /// Follow the node's pairing while mediamtx runs: when the LAN RTSP
    /// password changed (the node was paired, unpaired or paired anew), give
    /// mediamtx the new one, and on the next call close the sessions other
    /// machines still hold open with the old one. Called on every watch tick.
    pub async fn follow_pairing(&mut self) {
        let (Some(held), Some(pairing_json)) =
            (self.credentials.clone(), self.pairing_json.clone())
        else {
            return;
        };
        if !self.is_running() {
            return;
        }
        if self.evict_lan_readers {
            self.evict_lan_readers = !self.close_lan_readers().await;
        }
        let config_path = self.config_path.clone();
        let changed = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
            let rtsp_read = RtspReadKey::load(&pairing_json);
            if rtsp_read == held.rtsp_read {
                return Ok(None);
            }
            let next = Credentials {
                api: held.api,
                rtsp_read,
            };
            let yaml = with_credentials(&std::fs::read_to_string(&config_path)?, &next)?;
            write_atomic(&config_path, yaml.as_bytes(), CONFIG_MODE)?;
            Ok(Some(next))
        })
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e)));
        match changed {
            Ok(None) => {}
            Ok(Some(next)) => {
                tracing::info!(
                    lan_rtsp = next.rtsp_read.is_some(),
                    "mediamtx_rtsp_read_access_changed"
                );
                self.credentials = Some(next);
                self.evict_lan_readers = true;
            }
            Err(e) => tracing::warn!(error = %e, "mediamtx_rtsp_read_access_not_updated"),
        }
    }

    /// Close every RTSP session another machine reads from. `false` when the
    /// control API did not list them.
    async fn close_lan_readers(&self) -> bool {
        let Some(credentials) = &self.credentials else {
            return true;
        };
        let Some(sessions) = self.api_get("/v3/rtspsessions/list").await else {
            return false;
        };
        for id in lan_readers(&sessions) {
            let path = format!("/v3/rtspsessions/kick/{id}");
            let closed = post(self.api_port, &path, &credentials.api).await;
            tracing::info!(session = %id, closed, "mediamtx_lan_reader_closed");
        }
        true
    }

    /// The owned snapshot the blocking render works from, so nothing borrows
    /// `self` across the `spawn_blocking` boundary.
    fn render_inputs(&self, streams: Vec<(String, String)>) -> ConfigRenderJob {
        ConfigRenderJob {
            profile: self.profile,
            api_port: self.api_port,
            rtsp_port: self.rtsp_port,
            webrtc_port: self.webrtc_port,
            hls_port: self.hls_port,
            playback_port: self.playback_port,
            recording: self.recording.clone(),
            streams,
            lan_ips: None,
        }
    }

    /// Spawn `mediamtx <config>` through [`ManagedProcess`] and gate on the
    /// RTSP listener accepting.
    ///
    /// `Ok(true)` means the process is up: either the RTSP gate passed, or it
    /// timed out while the process is still alive, since a slow listener may
    /// still come up and is logged rather than treated as fatal. `Ok(false)`
    /// means the process is already gone — the case a rejected config produces,
    /// and the one that must not be reported as a successful start.
    ///
    /// `write_config` must have been called first. Idempotent: a still-alive
    /// process stays.
    pub async fn start(&mut self) -> std::io::Result<bool> {
        if let Some(p) = self.process.as_mut() {
            if p.is_running() {
                return Ok(true);
            }
            self.process = None;
        }
        let (program, leading) = self
            .command
            .split_first()
            .ok_or_else(|| std::io::Error::other("no media server program"))?;
        let mut args = leading.to_vec();
        args.push(self.config_path.to_string_lossy().into_owned());
        let mut p = ManagedProcess::spawn_capturing_stdout("mediamtx", program, &args)?;
        // Drain both pipes in the background: mediamtx writes its log to
        // stdout, and a pipe nobody reads fills at 64 KB and blocks mediamtx's
        // next write (freezing the whole video pipeline while the process
        // still looks alive).
        if let Some(stdout) = p.take_stdout() {
            tokio::spawn(drain_mediamtx_log(stdout));
        }
        if let Some(stderr) = p.take_stderr() {
            tokio::spawn(drain_mediamtx_log(stderr));
        }
        self.process = Some(p);

        let ready = wait_for_tcp_port("127.0.0.1", self.rtsp_port, RTSP_BIND_TIMEOUT).await;
        if !ready {
            // A listener that is merely slow may still come up, so that stays
            // non-fatal. A process that has ALREADY EXITED is a different
            // thing entirely: mediamtx refuses to start at all on an
            // unrecognised config key, and exits immediately, so this is
            // exactly the shape a config it does not understand takes. Calling
            // that "started" left the whole video pipeline dark behind a single
            // log line, with every downstream surface reporting a healthy
            // service.
            if !self.is_running() {
                tracing::error!(
                    port = self.rtsp_port,
                    config = %self.config_path.display(),
                    "mediamtx_exited_before_rtsp_ready"
                );
                return Ok(false);
            }
            tracing::error!(
                port = self.rtsp_port,
                timeout_s = RTSP_BIND_TIMEOUT.as_secs(),
                "mediamtx_rtsp_port_not_ready"
            );
        }
        Ok(true)
    }

    /// True while the mediamtx process has not exited.
    pub fn is_running(&mut self) -> bool {
        match self.process.as_mut() {
            Some(p) => p.is_running(),
            None => false,
        }
    }

    /// Adopt a stand-in process as the running mediamtx (tests only), so a
    /// test can tell whether a recovery restarted mediamtx.
    #[cfg(test)]
    pub(crate) fn adopt_process(&mut self, process: ManagedProcess) {
        self.process = Some(process);
    }

    /// The running mediamtx's PID (tests only).
    #[cfg(all(test, unix))]
    pub(crate) fn pid(&self) -> Option<u32> {
        self.process.as_ref().and_then(ManagedProcess::pid)
    }

    /// Graceful teardown of the process group, and cleanup of the config file
    /// and the published key.
    pub async fn stop(&mut self) {
        if let Some(mut p) = self.process.take() {
            p.terminate(Duration::from_secs(5)).await;
        }
        let _ = std::fs::remove_file(&self.config_path);
        self.evict_lan_readers = false;
        if self.credentials.take().is_some() {
            let _ = std::fs::remove_file(&self.api_key_path);
        }
    }

    /// `GET path` on this mediamtx's control API with this start's key.
    async fn api_get(&self, path: &str) -> Option<serde_json::Value> {
        get_json(self.api_port, path, &self.credentials.as_ref()?.api).await
    }

    /// Probe the API: is the named path ready? `GET /v3/paths/get/<name>` →
    /// `data["ready"] == true`. Looks the path up BY NAME (`main`), never by
    /// list index. `false` when the API is unreachable / non-200 / the field
    /// is absent.
    pub async fn path_ready(&self, name: &str) -> bool {
        self.api_get(&format!("/v3/paths/get/{name}"))
            .await
            .and_then(|data| data.get("ready")?.as_bool())
            .unwrap_or(false)
    }

    /// Whether the control API answers at all. A mediamtx whose process is
    /// alive but whose API does not answer is frozen and needs a restart.
    pub async fn api_answers(&self) -> bool {
        self.api_get("/v3/paths/list").await.is_some()
    }

    /// Read the cumulative `bytesReceived` counter for the named path — the
    /// authoritative "data is actually arriving from the encoder" signal for
    /// the orchestrator's inbound-stall watchdog + bytes/s telemetry. `None`
    /// when the API is unreachable / non-200 / the path is absent / the field
    /// is missing or negative.
    pub async fn inbound_bytes(&self, name: &str) -> Option<u64> {
        let data = self.api_get(&format!("/v3/paths/get/{name}")).await?;
        data.get("bytesReceived")?.as_u64()
    }
}

/// Drain one of mediamtx's output pipes (it logs to stdout; stderr carries
/// startup failures) so neither 64 KB pipe can fill and block mediamtx's next
/// write, which would freeze the pipeline while the process still looks alive.
/// mediamtx runs at `logLevel: warn`, so every line it emits is a warning or an
/// error worth seeing (a slow reader discarding frames, a refused publisher)
/// and the volume is low; they are logged at warn.
async fn drain_mediamtx_log<R: tokio::io::AsyncRead + Unpin>(stream: R) {
    let mut lines = ados_proc::lines::BoundedLines::new(stream);
    while let Some(line) = lines.next_line().await {
        let text = crate::stderr_drain::loggable(&line);
        if !text.is_empty() {
            tracing::warn!(line = %text, "mediamtx_log");
        }
    }
}
