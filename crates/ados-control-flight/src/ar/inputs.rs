//! Scene inputs from the state snapshot, the camera roster and the view
//! demand.

use ados_protocol::camera_pose::{CameraPose, YawFrame};
use ados_protocol::framebus::mono_ns;

use super::*;

pub(super) fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}

pub(super) fn arr(v: &Value) -> Option<Vec<f64>> {
    v.as_array()?.iter().map(Value::as_f64).collect()
}

/// The scene inputs from a state snapshot, the route of the mission it names
/// and the `pilot`/`follow` kinds.
pub fn scene_from(
    state: &Value,
    route: Arc<[MissionItem]>,
    ts_ms: i64,
    pilot: Option<&Value>,
    follow: Option<&Value>,
) -> SceneIn {
    let att = state.get("attitude");
    let lp = state.get("local_position").filter(|l| {
        l.get("age_ms")
            .and_then(Value::as_u64)
            .is_some_and(|a| a <= FRESH_MS)
    });
    let pose = match (att, lp) {
        (Some(a), Some(l)) => Some(Pose {
            ned: [
                f(l, "x").unwrap_or(0.0),
                f(l, "y").unwrap_or(0.0),
                f(l, "z").unwrap_or(0.0),
            ],
            roll: f(a, "roll").unwrap_or(0.0),
            pitch: f(a, "pitch").unwrap_or(0.0),
            yaw: f(a, "yaw").unwrap_or(0.0),
        }),
        _ => None,
    };
    let vel = lp.map_or([0.0; 3], |l| {
        [
            f(l, "vx").unwrap_or(0.0),
            f(l, "vy").unwrap_or(0.0),
            f(l, "vz").unwrap_or(0.0),
        ]
    });
    let home = state.get("home").and_then(|h| {
        let ned = arr(h.get("local_ned")?)?;
        Some(Home {
            lat_e7: h.get("lat_e7")?.as_i64()? as i32,
            lon_e7: h.get("lon_e7")?.as_i64()? as i32,
            alt_msl_m: f(h, "alt_msl_m")?,
            ned: [*ned.first()?, *ned.get(1)?, *ned.get(2)?],
        })
    });
    let mission = state
        .get("mission")
        .filter(|m| m.is_object())
        .map(|m| MissionIn {
            state: m
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("none")
                .to_owned(),
            seq: m.get("seq").and_then(Value::as_u64).map(|s| s as u16),
            items: route,
            wire: {
                // The frame carries the mission state, not the mirror's counters.
                let mut w = m.clone();
                if let Value::Object(o) = &mut w {
                    o.remove("rev");
                    o.remove("uploads_seen");
                }
                w
            },
        });
    let owner = pilot
        .and_then(|p| p.get("owner"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    SceneIn {
        ts_ms,
        pose,
        vel,
        groundspeed: state
            .get("velocity")
            .and_then(|v| f(v, "groundspeed"))
            .unwrap_or(0.0),
        armed: state.get("armed").and_then(Value::as_bool).unwrap_or(false),
        motion: motion_from(owner.as_deref(), pilot, follow),
        recovery: recovery_from(follow),
        owner,
        home,
        mission,
    }
}

/// The planned motion while a follow skill or a pilot go-to flies: the path
/// and goal from the pilot (or, without a pilot, from follow-me's own state),
/// the orbit from follow-me's mode, radius and target. A go-to never draws an
/// orbit: follow-me may hold an orbit subject without flying it.
pub(super) fn motion_from(
    owner: Option<&str>,
    pilot: Option<&Value>,
    follow: Option<&Value>,
) -> Option<MotionIn> {
    let follow_active = follow
        .and_then(|f| f.get("active"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let source = match (owner, pilot) {
        (Some("skill" | "goto"), Some(p)) => p,
        (None, _) if follow_active => follow?,
        _ => return None,
    };
    let plan_ne = source
        .get("plan_ned")
        .and_then(Value::as_array)
        .map(|pts| {
            pts.iter()
                .filter_map(arr)
                .filter(|p| p.len() >= 2)
                .map(|p| [p[0], p[1]])
                .collect()
        })
        .unwrap_or_default();
    let goal = source
        .get("goal_ned")
        .and_then(arr)
        .filter(|g| g.len() >= 2)
        .map(|g| [g[0], g[1], g.get(2).copied().unwrap_or(0.0)]);
    let setpoint_d = source
        .get("setpoint_ned")
        .and_then(arr)
        .and_then(|s| s.get(2).copied());
    let orbit = follow.filter(|_| owner != Some("goto")).and_then(|fs| {
        if fs.get("follow_mode").and_then(Value::as_str) != Some("orbit") {
            return None;
        }
        let t = arr(fs.get("target_ned")?)?;
        Some(Orbit {
            center_ne: [*t.first()?, *t.get(1)?],
            radius_m: f(fs, "orbit_radius_m")?,
            cw: fs.get("orbit_direction").and_then(Value::as_str) != Some("ccw"),
        })
    });
    Some(MotionIn {
        plan_ne,
        goal,
        setpoint_d,
        avoid_state: source
            .get("avoid_state")
            .and_then(Value::as_str)
            .unwrap_or("clear")
            .to_owned(),
        orbit,
    })
}

/// The follow phases that search for a lost subject.
const RECOVERY_PHASES: [&str; 3] = ["predicting", "repositioning", "searching"];

/// The search ellipse, vantage and predicted path while follow-me recovers a
/// lost subject; `None` in any other phase.
pub(super) fn recovery_from(follow: Option<&Value>) -> Option<RecoveryIn> {
    let fs = follow?;
    let phase = fs.get("phase").and_then(Value::as_str)?;
    if !RECOVERY_PHASES.contains(&phase) {
        return None;
    }
    let ne = |v: &Value| arr(v).filter(|p| p.len() >= 2).map(|p| [p[0], p[1]]);
    let area = fs.get("search_area").and_then(|a| {
        Some(SearchArea {
            center_ne: ne(a.get("center_ne")?)?,
            semi_major_m: f(a, "semi_major_m")?,
            semi_minor_m: f(a, "semi_minor_m")?,
            heading_deg: f(a, "heading_deg").unwrap_or(0.0),
        })
    });
    Some(RecoveryIn {
        area,
        vantage_ne: fs.get("vantage_ne").and_then(ne),
        predicted_ne: fs
            .get("predicted_path_ne")
            .and_then(Value::as_array)
            .map(|pts| pts.iter().filter_map(ne).collect())
            .unwrap_or_default(),
    })
}

/// Cameras for the scene plus the models published for the pilot, from where
/// each served camera points (`pose_of`).
pub fn cameras_from(
    roster: &[RosterCam],
    pose_of: impl Fn(&str) -> Option<CameraPose>,
    vehicle_yaw_deg: f64,
) -> (Vec<CameraIn>, BTreeMap<String, CameraModel>) {
    let mut cams = Vec::new();
    let mut models = BTreeMap::new();
    for r in roster {
        let camera = scene::camera_image(r.width, r.height, pose_of(&r.served_id));
        if let Some(m) = camera
            .as_ref()
            .ok()
            .and_then(|c| model_of(r, &c.pose, vehicle_yaw_deg))
        {
            models.insert(r.served_id.clone(), m);
        }
        cams.push(CameraIn {
            id: r.served_id.clone(),
            frame_w: r.width,
            frame_h: r.height,
            camera,
        });
    }
    (cams, models)
}

/// The model of a camera that points as `pose` says.
fn model_of(r: &RosterCam, pose: &CameraPose, vehicle_yaw_deg: f64) -> Option<CameraModel> {
    let hfov_deg = f64::from(pose.hfov_deg?);
    let half_h = (hfov_deg.to_radians() / 2.0).tan() * f64::from(r.height) / f64::from(r.width);
    let yaw_deg = f64::from(pose.yaw_deg?);
    Some(CameraModel {
        frame_w: r.width,
        frame_h: r.height,
        hfov_deg,
        vfov_deg: 2.0 * half_h.atan().to_degrees(),
        tilt_down_deg: -f64::from(pose.pitch_deg?),
        yaw_deg: match pose.yaw_frame {
            YawFrame::Vehicle => yaw_deg,
            YawFrame::Earth => wrap_deg(yaw_deg - vehicle_yaw_deg),
        },
        stabilised: pose.stabilised,
    })
}

/// The demanded AR layers per camera; cameras without an AR layer dropped.
pub(super) fn ar_demand(demand: &ViewDemand) -> BTreeMap<String, BTreeSet<String>> {
    demand
        .cameras
        .iter()
        .filter(|(_, l)| l.contains("ar_route") || l.contains("ar_motion"))
        .map(|(c, l)| (c.clone(), l.clone()))
        .collect()
}

/// `d` degrees in −180..180.
pub(super) fn wrap_deg(d: f64) -> f64 {
    (d + 540.0).rem_euclid(360.0) - 180.0
}

/// `(pitch, yaw)` of the camera a gimbal carries, degrees.
pub(super) fn gimbal_angles(cameras: &[CameraIn]) -> Option<(f64, f64)> {
    let pose = cameras
        .iter()
        .filter_map(|c| c.camera.as_ref().ok())
        .map(|c| &c.pose)
        .find(|p| p.gimbal)?;
    Some((pose.pitch_deg?.into(), pose.yaw_deg?.into()))
}

/// The host monotonic time, ns, of an `Instant` in the past: the clock camera
/// poses are stamped on.
pub(super) fn mono_ns_of(at: Instant) -> u64 {
    mono_ns().saturating_sub(u64::try_from(at.elapsed().as_nanos()).unwrap_or(u64::MAX))
}
