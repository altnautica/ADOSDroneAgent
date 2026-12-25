//! `/api/v1/display/*`: the local panel seen and driven from a client.
//!
//! The panel and its pages belong to `ados-display`. `GET /snapshot` serves the
//! frame it last rendered, `GET /page` the page it has open, `POST /page` asks
//! for another, and `/calibrate/{start,status}` starts the touch-calibration
//! wizard and reports its fit. Requests travel as files the display service
//! consumes, so a page request is refused while that service is not running:
//! its last published state outlives it.

mod framebuffer;

pub(crate) use framebuffer::DEFAULT_PANEL_DRIVER;

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ados_control_core::probe::{offload, unit_is_active};
use ados_control_core::routes::detail;
use ados_control_core::state::AppState;
use ados_protocol::paths::{LCD_PAGE_REQUEST_JSON, LCD_STATE_JSON};
use ados_protocol::sidecar::{file_age, read_fresh_from, write_json_atomic};
use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use parking_lot::Mutex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use self::framebuffer::Framebuffers;

const DISPLAY_UNIT: &str = "ados-display";

// ---------------------------------------------------------------------------
// Touch calibration.
// ---------------------------------------------------------------------------

/// The crosshairs of the panel's wizard, a 3x3 grid.
const CALIBRATION_TARGETS: u32 = 9;

/// The fit file format this build reads.
const CALIBRATION_VERSION: i64 = 1;

/// The latest start this process accepted: its id, and the unix ms it was made
/// at.
static CALIBRATION_REQUEST: Mutex<Option<(String, i64)>> = Mutex::new(None);

fn recalibrate_flag(run_dir: &Path) -> PathBuf {
    run_dir.join("recalibrate.flag")
}

/// Queue the panel's calibration wizard: the one-shot flag the display service
/// consumes on its next pass. Returns the flag's path.
pub(crate) fn request_calibration(run_dir: &Path) -> std::io::Result<PathBuf> {
    let flag = recalibrate_flag(run_dir);
    std::fs::create_dir_all(run_dir)?;
    std::fs::write(&flag, "1\n")?;
    Ok(flag)
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CalibrationStarted {
    pub requested: bool,
    pub target_count: u32,
    pub request_id: String,
}

#[derive(Debug, PartialEq, Serialize, JsonSchema)]
pub struct CalibrationStatus {
    /// A fit is saved, and it is newer than the latest start.
    pub calibrated: bool,
    /// A start is queued and the display service has not taken it yet.
    pub requested: bool,
    pub request_id: Option<String>,
    /// When the saved fit was written, in unix ms; null when there is none.
    pub calib_mtime_ms: Option<i64>,
}

fn unix_ms(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// `POST /api/v1/display/calibrate/start`: the operator then taps the
/// crosshairs on the panel, and the fit shows up in the status.
#[allow(clippy::result_large_err)]
pub async fn start_calibration(
    State(state): State<AppState>,
) -> Result<Json<CalibrationStarted>, Response> {
    if let Err(error) = request_calibration(&state.paths.run_dir) {
        tracing::warn!(%error, "touch calibration request not written");
        return Err(detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "calibration_request_failed",
        ));
    }
    let mut id = [0u8; 6];
    if getrandom::fill(&mut id).is_err() {
        return Err(detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "calibration_request_failed",
        ));
    }
    let request_id = hex::encode(id);
    *CALIBRATION_REQUEST.lock() = Some((request_id.clone(), unix_ms(SystemTime::now())));
    Ok(Json(CalibrationStarted {
        requested: true,
        target_count: CALIBRATION_TARGETS,
        request_id,
    }))
}

/// `GET /api/v1/display/calibrate/status`.
pub async fn calibration_status(State(state): State<AppState>) -> Json<CalibrationStatus> {
    let request = CALIBRATION_REQUEST.lock().clone();
    let fit = state.paths.etc_dir.join("touch.calib");
    let requested = recalibrate_flag(&state.paths.run_dir).exists();
    Json(calibration_view(&fit, requested, request))
}

/// `calibrated` means a usable fit newer than the latest request, so a poll
/// right after a start does not take the previous fit for the new one.
fn calibration_view(
    fit: &Path,
    requested: bool,
    request: Option<(String, i64)>,
) -> CalibrationStatus {
    let modified = std::fs::metadata(fit).and_then(|m| m.modified()).ok();
    let calib_mtime_ms = modified.map(unix_ms);
    let newer = request
        .as_ref()
        .is_none_or(|(_, at)| calib_mtime_ms.is_some_and(|ms| ms > *at));
    CalibrationStatus {
        calibrated: newer && has_fit(fit),
        requested,
        request_id: request.map(|(id, _)| id),
        calib_mtime_ms,
    }
}

/// Whether the file holds a fit: the known version, not a skip marker, and the
/// six numbers of the matrix.
fn has_fit(path: &Path) -> bool {
    let Some(blob) = std::fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
    else {
        return false;
    };
    let six_numbers =
        |m: &Vec<Value>| m.len() == 6 && m.iter().all(|v| v.as_f64().is_some_and(f64::is_finite));
    blob["version"] == CALIBRATION_VERSION
        && blob["calibrated"] == true
        && blob["matrix"].as_array().is_some_and(six_numbers)
}

// ---------------------------------------------------------------------------
// Snapshot.
// ---------------------------------------------------------------------------

/// The display service rewrites its snapshot about once a second; one older
/// than this is from a service that stopped, and the framebuffer is read
/// instead.
const SNAPSHOT_MAX_AGE: Duration = Duration::from_secs(5);

/// How long one read answers every poll.
const SNAPSHOT_REUSE: Duration = Duration::from_millis(800);

type SnapshotCache = Mutex<Option<(PathBuf, Instant, Arc<[u8]>)>>;
static SNAPSHOT: LazyLock<SnapshotCache> = LazyLock::new(Default::default);

/// The size the client will show the frame at. The panel is small, so the
/// whole frame is sent and the client scales it.
#[derive(Debug, Deserialize)]
pub struct SnapshotSize {
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
}

fn default_width() -> u32 {
    240
}

fn default_height() -> u32 {
    160
}

/// `GET /api/v1/display/snapshot`: a PNG of the panel.
pub async fn snapshot(State(state): State<AppState>, Query(size): Query<SnapshotSize>) -> Response {
    if !(64..=480).contains(&size.width) || !(64..=320).contains(&size.height) {
        return detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "width must be 64 to 480 and height 64 to 320",
        );
    }
    let paths = Arc::clone(&state.paths);
    let png = offload(move || {
        let conf = paths.etc_dir.join("display.conf");
        frame(&paths.run_dir, &conf, &Framebuffers::default())
    })
    .await
    .flatten();
    let Some(png) = png else {
        return detail(StatusCode::NOT_FOUND, "no_lcd_bound");
    };
    let headers = [
        (header::CONTENT_TYPE, "image/png"),
        (header::CACHE_CONTROL, "max-age=1"),
    ];
    (headers, axum::body::Bytes::from_owner(png)).into_response()
}

/// The panel's current frame: the one the display service rendered, else a
/// read of the framebuffer the panel is bound to.
fn frame(run_dir: &Path, conf: &Path, framebuffers: &Framebuffers) -> Option<Arc<[u8]>> {
    let rendered = run_dir.join("lcd-snapshot.png");
    if let Some((of, at, png)) = SNAPSHOT.lock().as_ref() {
        if *of == rendered && at.elapsed() < SNAPSHOT_REUSE {
            return Some(Arc::clone(png));
        }
    }
    let at = Instant::now();
    let live = file_age(&rendered, SystemTime::now()).is_some_and(|age| age <= SNAPSHOT_MAX_AGE);
    let png: Arc<[u8]> = live
        .then(|| std::fs::read(&rendered).ok())
        .flatten()
        .filter(|png| !png.is_empty())
        .or_else(|| framebuffers.png(&display_conf(conf).unwrap_or_default()))?
        .into();
    *SNAPSHOT.lock() = Some((rendered, at, Arc::clone(&png)));
    Some(png)
}

/// The panel configuration the display installer writes, as `key=value` lines.
/// `None` when the file is absent, unreadable or empty.
pub(crate) fn display_conf(path: &Path) -> Option<std::collections::BTreeMap<String, String>> {
    let text = std::fs::read_to_string(path).ok()?;
    let conf: std::collections::BTreeMap<_, _> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    (!conf.is_empty()).then_some(conf)
}

// ---------------------------------------------------------------------------
// Pages.
// ---------------------------------------------------------------------------

/// What the display service publishes about its navigator.
#[derive(Debug, Default, Deserialize)]
struct PublishedPages {
    #[serde(default)]
    active_page_id: Option<String>,
    #[serde(default)]
    modal_stack: Vec<String>,
    /// Every page the running build can open.
    #[serde(default)]
    route_ids: Vec<String>,
}

fn published(run_dir: &Path) -> Option<PublishedPages> {
    let path = run_dir.join(LCD_STATE_JSON);
    read_fresh_from(&path, "lcd-state", SystemTime::now()).last_written()
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DisplayPage {
    /// Whether a display service has published its state.
    pub available: bool,
    pub active_page: Option<String>,
    pub modal_stack: Vec<String>,
}

/// `GET /api/v1/display/page`.
pub async fn page(State(state): State<AppState>) -> Json<DisplayPage> {
    let pages = published(&state.paths.run_dir);
    Json(DisplayPage {
        available: pages.is_some(),
        active_page: pages
            .as_ref()
            .and_then(|p| p.active_page_id.clone())
            .filter(|id| !id.is_empty()),
        modal_stack: pages.map(|p| p.modal_stack).unwrap_or_default(),
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PageRequest {
    /// A page id, 1 to 32 characters.
    pub page: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PageRequested {
    pub ok: bool,
    pub active_page: String,
}

/// `POST /api/v1/display/page`.
#[allow(clippy::result_large_err)]
pub async fn open_page(
    State(state): State<AppState>,
    Json(request): Json<PageRequest>,
) -> Result<Json<PageRequested>, Response> {
    if !(1..=32).contains(&request.page.chars().count()) {
        return Err(detail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "page must be 1 to 32 characters",
        ));
    }
    let running = unit_is_active(DISPLAY_UNIT).await;
    request_page(&state.paths.run_dir, request.page.trim(), running)
}

/// Queue `page` for the display service. `running` is whether it is there to
/// take it.
#[allow(clippy::result_large_err)]
fn request_page(
    run_dir: &Path,
    page: &str,
    running: bool,
) -> Result<Json<PageRequested>, Response> {
    let refused =
        |status, body: Value| Err((status, Json(json!({ "detail": body }))).into_response());
    let mut valid = published(run_dir).map(|p| p.route_ids).unwrap_or_default();
    valid.retain(|id| !id.is_empty());
    if valid.is_empty() || !running {
        return refused(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "ok": false, "error": "E_DISPLAY_NOT_RUNNING", "page": page }),
        );
    }
    if !valid.iter().any(|id| id == page) {
        valid.sort_unstable();
        valid.dedup();
        return refused(
            StatusCode::BAD_REQUEST,
            json!({ "ok": false, "error": "unknown_page", "page": page, "valid": valid }),
        );
    }
    let body = json!({ "page": page, "requested_at_ms": unix_ms(SystemTime::now()) });
    if let Err(error) = write_json_atomic(&run_dir.join(LCD_PAGE_REQUEST_JSON), &body, 0o644) {
        tracing::warn!(%error, "display page request not written");
        return Err(detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "page_request_persist_failed",
        ));
    }
    Ok(Json(PageRequested {
        ok: true,
        active_page: page.to_string(),
    }))
}

#[cfg(test)]
mod tests;
