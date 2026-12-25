//! A guard's back-away on a forward-looking tier (`depth`, `camera`). The
//! subject brake and the person guard back the vehicle straight away from
//! someone near, mostly the way it came; on a forward camera's map that way
//! was seen as the vehicle flew it, so the seen-space hold lets the
//! back-away through, though anyone may have walked into it since (a
//! crossing walker last tracked tens of seconds before, backed into at
//! 1 m/s with the motion 160° off the nose), and backing along a walker's
//! own path only keeps them coming. A back-away along a way the camera has
//! not seen well inside its view lately ([`ViewLog::looked`]) is flown
//! instead along the seen way that keeps everyone near clearest over
//! [`HORIZON_S`] (their own motion counted), never closing on anyone near and
//! no further than the seen-clear range there allows (a sidestep in view);
//! only [`RETREAT_CREEP_MPS`] of the back-away leaves those ways. The nose
//! turns at the profile's own yaw rate ([`Pilot::look_limits`]) to look away
//! from everyone near, into what the vehicle would back into, and starts as
//! soon as someone walks up, before the back-away is due: whoever else comes
//! from behind is then seen, and the back-away flies on along what the camera
//! sees. Once it ends the nose turns back to whoever the guard acts on. This
//! holds for every owner; under the operator's sticks the nose stays theirs.

use ados_protocol::camera_pose::{CameraPose, YawFrame};
use ados_protocol::pilot::{AvoidMode, SensingTier};

use super::mover_guard::LOOK_ZONE_M;
use super::subject_guard::Subject;
use crate::core::{limit, Pilot};
use crate::geo::{self, V2};
use crate::model::GoalLimits;

/// The most a back-away flies along a way the camera has not looked along
/// lately, m/s.
pub const RETREAT_CREEP_MPS: f32 = 0.3;
/// How far off a heading a camera of unknown pose looks along a way, degrees:
/// inside an 87° camera's half view, with the body's width to spare.
const VIEW_HALF_DEG: f32 = 40.0;
/// The body's width to spare inside a camera's own half view, degrees.
const VIEW_EDGE_DEG: f32 = 3.5;
/// A camera pitched further than this looks along no way, degrees.
const VIEW_PITCH_MAX_DEG: f32 = 45.0;
/// The half view of a camera that looks along none.
const NO_VIEW: f32 = -1.0;
/// A camera pose older than this no longer says where the camera looks, ms.
const POSE_FRESH_MS: u64 = 1000;
/// How long a way the camera looked along counts at all, ms.
pub const RECENT_MS: u64 = 1000;
/// A way counts as seen this far inside the view's edge, degrees: flown
/// along the edge itself, the vehicle passes whoever stands just out of view
/// on that side ...
const VIEW_SIDE_DEG: f32 = 15.0;
/// ... and further inside by this much per second since the camera looked,
/// degrees: someone out of view walks in across it (1.4 m/s, 2.3 m off).
const CROSS_DPS: f32 = 35.0;
/// A hold's heading leads the nose by at most this long at the profile's yaw
/// rate while the nose turns for a guard, s.
pub(super) const TURN_LEAD_S: f32 = 0.5;
/// The headings logged for that, one per this many ms.
const LOG_EVERY_MS: u64 = 100;
const LOG_LEN: usize = (RECENT_MS / LOG_EVERY_MS) as usize + 1;
/// The ways tried all round (10° apart).
const WAYS: usize = 36;
/// The least speed a sidestep may fly, m/s (under the goal's cap): a
/// sideways step clears a walker's path at least this fast.
const ESCAPE_MPS: f32 = 1.5;
/// How far ahead the clearance from everyone near is judged, s ...
const HORIZON_S: f32 = 2.0;
/// ... from this far ahead, s: judged from now, a vehicle already inside
/// the kept distance finds every way as near as it is now, and the
/// clearest no clearer than standing still.
const LEAD_S: f32 = 0.5;
/// What a way loses to look along per degree off the look so far, degrees:
/// two gaps between people that grow and shrink in turn do not swing the
/// nose to and fro.
const LOOK_KEEP: f32 = 0.15;
/// How long the nose keeps looking away after the last tick someone near
/// called for it, ms.
const RETREAT_LOOK_MS: u64 = 1000;
/// How long after that the nose still turns at the profile's yaw rate, ms:
/// back to the way it flies or whoever it faces (a goal's rate left it
/// looking aside for seconds while a trajectory flew on).
const LOOK_RETURN_MS: u64 = 2000;

/// Where the camera looks: a bearing, off the nose or off true north, and
/// the half view it sees a way in.
#[derive(Debug, Clone, Copy)]
struct CameraLook {
    yaw: f32,
    off_nose: bool,
    half: f32,
    at_ms: u64,
}

/// The ways the camera looked lately (bearing, half view, when), one per
/// [`LOG_EVERY_MS`].
#[derive(Debug, Clone, Default)]
pub(in crate::core) struct ViewLog {
    log: [(f32, f32, u64); LOG_LEN],
    next: usize,
    camera: Option<CameraLook>,
}

impl ViewLog {
    /// The pose the vision engine's newest batch carries.
    pub(in crate::core) fn on_pose(&mut self, pose: Option<&CameraPose>, now_ms: u64) {
        let Some(pose) = pose.filter(|p| p.usable()) else {
            return;
        };
        let (Some(pitch), Some(yaw), Some(hfov)) = (pose.pitch_deg, pose.yaw_deg, pose.hfov_deg)
        else {
            return;
        };
        let half = if pitch.abs() > VIEW_PITCH_MAX_DEG {
            NO_VIEW
        } else {
            (hfov / 2.0 - VIEW_EDGE_DEG).to_radians()
        };
        self.camera = Some(CameraLook {
            yaw: yaw.to_radians(),
            off_nose: pose.yaw_frame == YawFrame::Vehicle,
            half,
            at_ms: now_ms,
        });
    }

    /// The camera's bearing and half view with the nose at `nose`: along the
    /// nose while no camera's pose is known.
    fn view(&self, nose: f32, now_ms: u64) -> (f32, f32) {
        match self
            .camera
            .filter(|c| now_ms.saturating_sub(c.at_ms) <= POSE_FRESH_MS)
        {
            Some(c) if c.off_nose => (nose + c.yaw, c.half),
            Some(c) => (c.yaw, c.half),
            None => (nose, VIEW_HALF_DEG.to_radians()),
        }
    }

    /// Log the view (`bearing`, `half`) at `now_ms`, once per
    /// [`LOG_EVERY_MS`].
    fn record(&mut self, bearing: f32, half: f32, now_ms: u64) {
        let last = self.log[(self.next + LOG_LEN - 1) % LOG_LEN].2;
        if last == 0 || now_ms >= last + LOG_EVERY_MS {
            self.log[self.next] = (bearing, half, now_ms.max(1));
            self.next = (self.next + 1) % LOG_LEN;
        }
    }

    /// The camera saw the way along bearing `b` lately: far enough inside a
    /// view of the last [`RECENT_MS`] that nobody then out of view stands on
    /// it by now.
    fn looked(&self, b: f32, now_ms: u64) -> bool {
        self.log.iter().any(|&(h, half, at)| {
            let age_s = now_ms.saturating_sub(at) as f32 / 1000.0;
            let side = (VIEW_SIDE_DEG + CROSS_DPS * age_s).to_radians();
            at != 0 && now_ms <= at + RECENT_MS && geo::wrap_pi(b - h).abs() <= half - side
        })
    }
}

impl Pilot {
    /// `v`, a velocity the subject brake or the separation guard set (`limits`
    /// carries [`limit::SUBJECT`], [`limit::PERSON`] or [`limit::AIRCRAFT`];
    /// `subject` the goal's subject), held to the ways the camera looked
    /// along lately on a forward-looking tier's live map, at most `v_cap`,
    /// and the look set
    /// ([`Pilot::retreat_look`]); `None` when nothing was held (looked
    /// along, slow, no back-away, another tier). Logs the view each tick.
    pub(super) fn retreat_view(
        &mut self,
        v: V2,
        subject: Option<&Subject>,
        limits: u16,
        v_cap: f32,
        now_ms: u64,
    ) -> Option<V2> {
        let nose = self.yaw(now_ms)?;
        let (view, half) = self.view_log.view(nose, now_ms);
        self.view_log.record(view, half, now_ms);
        if self.settings.pilot.avoid == AvoidMode::Off || !self.world.live_3d(now_ms) {
            return None;
        }
        let tier = self.world.tier();
        if !matches!(tier, SensingTier::Depth | SensingTier::Camera) {
            return None;
        }
        let pos = self.pos(now_ms)?;
        let p = [pos[0], pos[1]];
        let way_v = geo::bearing_of(v);
        let guarded = limits & (limit::SUBJECT | limit::PERSON | limit::AIRCRAFT) != 0;
        let backing = guarded && geo::norm(v) > RETREAT_CREEP_MPS;
        let rel = |g: &Subject| geo::sub(g.ne, p);
        // Someone who walks into the distance kept from them while the
        // vehicle stands, and everyone within the look zone of theirs.
        let comes = |g: &Subject| miss_m(rel(g), g.vel, [0.0; 2]) < g.keep;
        let near = |g: &Subject| geo::norm(rel(g)) - g.keep <= LOOK_ZONE_M || comes(g);
        // Someone else than the subject (whose guard is not armed until the
        // subject brake is): the nose turns before the back-away is due.
        let people = || self.mover_guards.people().iter().filter(|g| g.armed);
        let due = people().any(comes);
        if !backing && !due {
            return None;
        }
        let alone = !people().chain(self.mover_guards.aircraft()).any(near);
        let others = || {
            subject
                .into_iter()
                .chain(self.mover_guards.people())
                .chain(self.mover_guards.aircraft())
                .filter(|g| near(g))
        };
        let seen = backing && self.view_log.looked(way_v, now_ms);
        if alone {
            // Only the subject is near: it stays in view as far as the way
            // flown allows.
            let off_view = geo::wrap_pi(way_v - view).abs() > half;
            if !seen || (off_view && self.retreat_look(now_ms).is_some()) {
                self.retreat_look = Some((way_v, now_ms + RETREAT_LOOK_MS));
            }
        } else if due || !seen || self.retreat_look(now_ms).is_some() {
            // The look: the bearing furthest from everyone near, what the
            // camera last saw longest ago, kept to the side it already turns
            // to unless the other is well clearer.
            let from = self.retreat_look(now_ms).unwrap_or(view);
            let score = |b: f32| {
                let clear = others()
                    .map(|g| geo::wrap_pi(geo::bearing_of(rel(g)) - b).abs())
                    .fold(std::f32::consts::PI, f32::min);
                clear - LOOK_KEEP * geo::wrap_pi(b - from).abs()
            };
            let look = ways().max_by(|&a, &b| score(a).total_cmp(&score(b)));
            self.retreat_look = look.map(|b| (b, now_ms + RETREAT_LOOK_MS));
        }
        if !backing || seen {
            return None;
        }
        // Within 60° of the way to someone near; between two people a way out
        // sideways may lie a little toward one of them.
        let toward = |d: V2| others().any(|g| geo::dot(d, rel(g)) > 0.5 * geo::norm(rel(g)));
        // How far inside the kept distance flying `u` brings anyone near
        // over the horizon (0 when it keeps clear of all of them).
        let inside = |u: V2| {
            others()
                .map(|g| miss_m(rel(g), g.vel, u) - g.keep)
                .fold(0.0, f32::min)
        };
        let speed = v_cap.min(geo::norm(v).max(ESCAPE_MPS));
        // Along the ways looked along: the clearest, the nearest to `v`
        // among equals.
        let mut best = ([0.0; 2], inside([0.0; 2]));
        for b in ways().filter(|&b| self.view_log.looked(b, now_ms)) {
            let d = geo::bearing_unit(b);
            if toward(d) {
                continue;
            }
            let (_, max) = self.seen_rule(tier, self.world_clear_m(pos, d));
            for s in [geo::dot(v, d), speed] {
                let u = geo::scale(d, s.clamp(0.0, max));
                let c = inside(u);
                let nearer = geo::dist(u, v) < geo::dist(best.0, v);
                if c > best.1 + 1e-3 || (c > best.1 - 1e-3 && nearer) {
                    best = (u, c);
                }
            }
        }
        Some(geo::add(
            best.0,
            geo::clamp_len(geo::sub(v, best.0), RETREAT_CREEP_MPS),
        ))
    }

    /// The heading [`Pilot::retreat_view`] turns the nose to while someone
    /// comes or a back-away is flown (and [`RETREAT_LOOK_MS`] after).
    pub(in crate::core) fn retreat_look(&self, now_ms: u64) -> Option<f32> {
        self.retreat_look
            .filter(|&(_, until)| now_ms < until)
            .map(|(b, _)| b)
    }

    /// The heading the nose turns to for the guards on a forward-looking
    /// tier: away from everyone near for a back-away
    /// ([`Pilot::retreat_look`]), else to the person the guard acts on
    /// ([`Pilot::mover_look`]).
    pub(super) fn guard_look(&self, pos: V2, now_ms: u64) -> Option<f32> {
        self.retreat_look(now_ms)
            .or_else(|| self.mover_look(pos, now_ms))
    }

    /// The heading an owner with none of its own (a hold, the hard stop, the
    /// swarm) turns to for [`Pilot::guard_look`], leading `yaw` by at most
    /// [`TURN_LEAD_S`] at the profile's yaw rate.
    pub(super) fn guard_turn(&self, pos: V2, yaw: f32, now_ms: u64) -> Option<f32> {
        let look = self.guard_look(pos, now_ms)?;
        let lead = self.limits_now(now_ms).yaw_dps.to_radians() * TURN_LEAD_S;
        Some(yaw + geo::wrap_pi(look - yaw).clamp(-lead, lead))
    }

    /// The goal limits `gl` the nose turns at: while it looks away for a
    /// back-away ([`Pilot::retreat_look`]) and [`LOOK_RETURN_MS`]
    /// after, at the profile's own yaw rate (a goal's would take 6 s to look
    /// behind and as long to look back).
    pub(super) fn look_limits(&self, gl: &GoalLimits, now_ms: u64) -> GoalLimits {
        let mut l = *gl;
        if self
            .retreat_look
            .is_some_and(|(_, until)| now_ms < until + LOOK_RETURN_MS)
        {
            let dps = self.limits_now(now_ms).yaw_dps;
            l.yaw_dps = l.yaw_dps.max(dps);
            l.yaw_dps2 = l.yaw_dps2.max(2.0 * dps);
        }
        l
    }
}

/// The [`WAYS`] all round, as bearings.
fn ways() -> impl Iterator<Item = f32> {
    (0..WAYS).map(|k| std::f32::consts::TAU * k as f32 / WAYS as f32)
}

/// The nearest a person at `r` from the vehicle, moving at `w`, comes from
/// [`LEAD_S`] to [`HORIZON_S`] ahead while the vehicle flies `u`, m.
fn miss_m(r: V2, w: V2, u: V2) -> f32 {
    let dv = geo::sub(w, u);
    let vv = geo::dot(dv, dv);
    let t = if vv < 1e-6 {
        LEAD_S
    } else {
        (-geo::dot(r, dv) / vv).clamp(LEAD_S, HORIZON_S)
    };
    geo::norm(geo::add(r, geo::scale(dv, t)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_way_counts_as_looked_along_for_a_while() {
        let deg = |d: f32| d.to_radians();
        let half = deg(VIEW_HALF_DEG);
        let mut log = ViewLog::default();
        assert!(!log.looked(0.0, 1_000));
        // Looking north, then turning east over a second.
        for k in 0..=10 {
            log.record(deg(9.0 * k as f32), half, 1_000 + 100 * k);
        }
        let now = 2_000;
        // Well inside the newest view, not along its edge.
        assert!(log.looked(deg(110.0), now));
        assert!(!log.looked(deg(120.0), now));
        assert!(!log.looked(deg(180.0), now));
        // Where it looked 0.6 s ago, 4° of the view still count ...
        assert!(log.looked(deg(35.0), now));
        assert!(!log.looked(deg(25.0), now));
        // ... and nothing of a view a second old: anyone crossed it since.
        assert!(!log.looked(0.0, now));
        assert!(log.looked(deg(90.0), now + 700));
        assert!(!log.looked(deg(90.0), now + 800));
        // Ticks closer than the log's step add nothing.
        log.record(deg(180.0), half, 2_050);
        assert!(!log.looked(deg(180.0), 2_050));
    }

    #[test]
    fn a_turned_gimbal_looks_where_it_points_not_along_the_nose() {
        let deg = |d: f32| d.to_radians();
        let gimbal = |yaw: f32, frame| CameraPose {
            gimbal: true,
            stabilised: true,
            yaw_frame: frame,
            yaw_deg: Some(yaw),
            ..CameraPose::fixed("main", 1, -15.0, 87.0)
        };
        let mut log = ViewLog::default();
        // No camera pose: along the nose.
        assert_eq!(log.view(deg(10.0), 1_000).0, deg(10.0));
        // Turned 90° right of a nose at 10°.
        log.on_pose(Some(&gimbal(90.0, YawFrame::Vehicle)), 1_000);
        let (b, half) = log.view(deg(10.0), 1_100);
        assert!((b - deg(100.0)).abs() < 1e-4, "{b}");
        assert!((half - deg(40.0)).abs() < 1e-4, "{half}");
        // Held on a true bearing whatever the nose does.
        log.on_pose(Some(&gimbal(-90.0, YawFrame::Earth)), 1_200);
        assert!((log.view(deg(10.0), 1_300).0 - deg(-90.0)).abs() < 1e-4);
        // Looking down it sees no way at all.
        let down = CameraPose {
            pitch_deg: Some(-80.0),
            ..gimbal(0.0, YawFrame::Vehicle)
        };
        log.on_pose(Some(&down), 1_400);
        let (b, half) = log.view(0.0, 1_500);
        log.record(b, half, 1_500);
        assert!(!log.looked(0.0, 1_500));
        // A camera whose pose went quiet is taken along the nose again.
        assert_eq!(
            log.view(0.0, 1_400 + POSE_FRESH_MS + 1),
            (0.0, deg(VIEW_HALF_DEG))
        );
    }

    #[test]
    fn a_walker_is_missed_by_stepping_off_their_path() {
        // A walker 4 m north walking south at 1.4 m/s: standing, they pass
        // within 1.2 m in the horizon; a step east at 1.5 m/s keeps 2.9 m.
        let (r, w) = ([4.0, 0.0], [-1.4, 0.0]);
        let still = miss_m(r, w, [0.0, 0.0]);
        let side = miss_m(r, w, [0.0, 1.5]);
        assert!((still - 1.2).abs() < 1e-4, "{still}");
        assert!(side > 2.9 && side < 3.0, "{side}");
        // Walking away from the vehicle, nearest at the lead.
        assert!((miss_m(r, [1.4, 0.0], [0.0, 0.0]) - 4.7).abs() < 1e-4);
        // A standing person backed away from, the faster the clearer.
        let slow = miss_m([1.0, 0.0], [0.0; 2], [-0.5, 0.0]);
        assert!(miss_m([1.0, 0.0], [0.0; 2], [-1.5, 0.0]) > slow && slow > 1.0);
    }
}
