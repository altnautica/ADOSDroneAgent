//! The association passes: which detection each track takes on a frame.

use ados_protocol::framebus::TrackState;

use super::assign::Assigner;
use super::kalman::Box4;
use super::track::Track;
use super::MotConfig;

/// One input detection as association sees it.
#[derive(Debug, Clone, Copy)]
pub(super) struct DetView {
    pub bbox: Box4,
    pub score: f32,
    pub class: u16,
    pub world: Option<[f64; 3]>,
    /// False for a box-less percept or a score below [`MotConfig::low_score`].
    pub active: bool,
    /// Index of the track that took it this frame.
    pub track: Option<usize>,
}

/// Reused buffers of the association passes.
#[derive(Debug, Default)]
pub(super) struct Workspace {
    assigner: Assigner,
    rows: Vec<usize>,
    cols: Vec<usize>,
    pairs: Vec<(usize, usize)>,
}

/// Match tracks to detections, best evidence first (see the module docs of
/// [`super`]).
pub(super) fn associate(
    tracks: &mut [Track],
    dets: &mut [DetView],
    ws: &mut Workspace,
    cfg: &MotConfig,
) {
    pass(
        tracks,
        dets,
        ws,
        |t| t.state != TrackState::Tentative,
        |d| d.score >= cfg.high_score,
        |t, d| {
            let (x, y) = d.bbox.center();
            let ocm = cfg.momentum_weight * t.direction_cost(x, y) * d.score;
            iou_cost(&t.pred, &d.bbox, cfg.match_iou)
                .or_else(|| drift_cost(t, d, cfg))
                .map(|c| c + ocm)
        },
    );
    pass(
        tracks,
        dets,
        ws,
        |t| t.state != TrackState::Tentative,
        |d| d.score < cfg.high_score,
        |t, d| iou_cost(&t.pred, &d.bbox, cfg.low_match_iou),
    );
    pass(
        tracks,
        dets,
        ws,
        |t| t.state != TrackState::Tentative,
        |d| d.score >= cfg.high_score,
        |t, d| iou_cost(&t.last_obs, &d.bbox, cfg.recovery_iou),
    );
    pass(
        tracks,
        dets,
        ws,
        |t| t.state == TrackState::Tentative,
        |d| d.score >= cfg.high_score,
        |t, d| iou_cost(&t.pred, &d.bbox, cfg.tentative_iou).or_else(|| drift_cost(t, d, cfg)),
    );
}

/// The cost of a detection a track's predicted box no longer overlaps, for a
/// track that went without a look since its last measurement (lost, or outside
/// what the detector looked at): inside its grown position uncertainty and of
/// its size. Always above any overlap's cost.
fn drift_cost(t: &Track, d: &DetView, cfg: &MotConfig) -> Option<f32> {
    if (t.state != TrackState::Lost && !t.unwatched) || cfg.lost_gate <= 0.0 {
        return None;
    }
    let ratio = t.pred.height() / d.bbox.height().max(1.0);
    let similar = ratio <= cfg.max_height_ratio && ratio * cfg.max_height_ratio >= 1.0;
    let ((x, y), (px, py)) = (d.bbox.center(), t.pred.center());
    let near = (x - px).hypot(y - py) <= cfg.lost_max_dist_h * t.pred.height();
    let d2 = t.kf.center_distance2(x, y);
    (similar && near && d2 <= cfg.lost_gate).then_some(1.0 + 0.5 * d2 / cfg.lost_gate)
}

fn iou_cost(a: &Box4, b: &Box4, min_iou: f32) -> Option<f32> {
    let iou = a.iou(b);
    (iou >= min_iou).then_some(1.0 - iou)
}

/// One association pass: every live, unmatched track that `row_ok` admits
/// against every active, unmatched detection that `col_ok` admits, with the
/// pairs `cost` allows, solved for the least total cost. Same class only.
fn pass(
    tracks: &mut [Track],
    dets: &mut [DetView],
    ws: &mut Workspace,
    row_ok: impl Fn(&Track) -> bool,
    col_ok: impl Fn(&DetView) -> bool,
    cost: impl Fn(&Track, &DetView) -> Option<f32>,
) {
    let Workspace {
        assigner,
        rows,
        cols,
        pairs,
    } = ws;
    rows.clear();
    rows.extend(
        (0..tracks.len())
            .filter(|&i| tracks[i].det.is_none() && !tracks[i].removed && row_ok(&tracks[i])),
    );
    cols.clear();
    cols.extend(
        (0..dets.len()).filter(|&i| dets[i].active && dets[i].track.is_none() && col_ok(&dets[i])),
    );
    if rows.is_empty() || cols.is_empty() {
        return;
    }
    assigner.reset(rows.len(), cols.len());
    for (r, &ti) in rows.iter().enumerate() {
        for (c, &di) in cols.iter().enumerate() {
            if tracks[ti].class != dets[di].class {
                continue;
            }
            if let Some(x) = cost(&tracks[ti], &dets[di]) {
                assigner.set(r, c, x);
            }
        }
    }
    assigner.solve(pairs);
    for &(r, c) in pairs.iter() {
        tracks[rows[r]].det = Some(cols[c]);
        dets[cols[c]].track = Some(rows[r]);
    }
}
