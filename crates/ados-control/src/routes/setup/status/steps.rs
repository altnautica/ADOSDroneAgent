//! The onboarding steps and where each stands. Pure over what the status has
//! already gathered.

use std::collections::BTreeSet;

use crate::routes::setup::hardware;
use crate::routes::setup::model::{
    HardwareCheckItem, HardwareCheckStatus, HardwareState, SetupStep, SetupStepState as State,
};

/// What the steps are derived from.
pub struct Inputs<'a> {
    /// `agent.profile` as the config has it.
    pub profile: &'a str,
    /// The operator chose it.
    pub profile_confirmed: bool,
    /// An address or the access point is up.
    pub network_up: bool,
    /// MAVLink telemetry is live.
    pub fc_connected: bool,
    pub video_running: bool,
    /// The tunnel is running.
    pub tunnel_running: bool,
    /// The region the radio is pinned to, when it is.
    pub region: Option<&'a str>,
    pub hardware: &'a HardwareCheckStatus,
    /// The operator chose no local display.
    pub display_skipped: bool,
    /// A ground station holds a drone's receive key.
    pub radio_bound: bool,
    /// Its radio is ready and no drone has its key yet.
    pub radio_ready: bool,
    /// A ground station's media server is up: it serves the video it receives.
    pub ground_video: bool,
    pub mission_control: &'a str,
}

fn step(
    id: &str,
    label: &str,
    state: State,
    detail: impl Into<String>,
    (action, href): (&str, &str),
) -> SetupStep {
    SetupStep {
        id: id.into(),
        label: label.into(),
        state,
        detail: detail.into(),
        action_label: action.into(),
        href: href.into(),
    }
}

fn done_or(done: bool, otherwise: State) -> State {
    if done {
        State::Complete
    } else {
        otherwise
    }
}

/// The steps this node goes through, in order. A ground station has no flight
/// controller of its own and gains the receiver; a display is offered where one
/// can be attached.
pub fn all(on: &Inputs<'_>) -> Vec<SetupStep> {
    let ground = on.profile == "ground_station";
    let mut steps = vec![welcome(on), profile(on), region(on), check(on)];
    if !ground {
        steps.push(flight_controller(on));
    }
    steps.push(video(on, ground));
    if ground {
        steps.push(receiver(on));
    }
    if ground || on.profile == "visor" {
        steps.push(display(on));
    }
    steps.push(remote_access(on));
    steps.push(finish(on));
    steps
}

fn welcome(on: &Inputs<'_>) -> SetupStep {
    let detail = if on.network_up {
        "Device identity available"
    } else {
        "Bring up Wi-Fi, hotspot, USB tether, or LAN to continue."
    };
    let state = done_or(on.network_up, State::NeedsAction);
    step("welcome", "Welcome", state, detail, ("", ""))
}

fn profile(on: &Inputs<'_>) -> SetupStep {
    let offered = matches!(on.profile, "drone" | "ground_station" | "visor");
    let confirmed = on.profile_confirmed && offered;
    let detail = if confirmed {
        format!("Confirmed as {}", on.profile)
    } else {
        "Confirm or change the profile for this device".into()
    };
    let state = done_or(confirmed, State::NeedsAction);
    let action = ("Choose profile", "/setup?step=profile");
    step("profile", "Profile", state, detail, action)
}

/// Never blocks: transmitting unrestricted is a valid choice that needs no
/// action.
fn region(on: &Inputs<'_>) -> SetupStep {
    let detail = match on.region {
        Some(region) => format!("Pinned to {region}"),
        None => "Unrestricted (default). You are responsible for local RF compliance.".to_string(),
    };
    let state = done_or(on.region.is_some(), State::Optional);
    let action = ("Set operating region", "/setup?step=region");
    step("region", "Operating region", state, detail, action)
}

fn check(on: &Inputs<'_>) -> SetupStep {
    let (state, detail) = hardware::step(on.hardware);
    let action = ("Open hardware check", "/setup?step=hardware_check");
    step("hardware_check", "Hardware check", state, detail, action)
}

fn item<'a>(on: &Inputs<'a>, id: &str) -> Option<&'a HardwareCheckItem> {
    on.hardware.items.iter().find(|i| i.id == id)
}

fn is_ok(item: Option<&HardwareCheckItem>) -> bool {
    item.is_some_and(|i| i.state == HardwareState::Ok)
}

/// Complete when the controller answers: over MAVLink, or as an MSP controller,
/// which never sends a heartbeat.
fn flight_controller(on: &Inputs<'_>) -> SetupStep {
    let fc = item(on, "fc");
    let answers = is_ok(fc);
    let detail = match fc.filter(|i| !i.detail.is_empty()) {
        _ if on.fc_connected => "MAVLink telemetry is live.".to_string(),
        Some(i) if answers || i.fix_hint.is_empty() => i.detail.clone(),
        Some(i) => format!("{} {}", i.detail, i.fix_hint),
        None if answers => "Flight controller detected.".to_string(),
        None => "No flight controller detected on USB/serial. Connect the FC over USB and \
                 re-check."
            .to_string(),
    };
    let state = done_or(on.fc_connected || answers, State::NeedsAction);
    let action = ("Open MAVLink", "/mavlink.html");
    step("mavlink", "Flight controller", state, detail, action)
}

fn video(on: &Inputs<'_>, ground: bool) -> SetupStep {
    let live = on.video_running || (ground && on.ground_video);
    let detail = if on.video_running {
        "WHEP video is live"
    } else if live {
        "Serving the received video."
    } else if is_ok(item(on, "camera")) {
        "Camera detected. Click Start video to begin streaming."
    } else {
        "No camera or receiver detected. Skip if you do not need video on this device."
    };
    let state = done_or(live, State::NeedsAction);
    let action = ("Open Video", "/video.html");
    step("video", "Video", state, detail, action)
}

/// Bound to a drone is this step's goal; whether video flows is the video
/// step's.
fn receiver(on: &Inputs<'_>) -> SetupStep {
    let live = on.video_running || on.ground_video;
    let detail = if live {
        "Receiving WFB video."
    } else if on.radio_bound {
        "Bound to a drone."
    } else if on.radio_ready {
        "Ready, no drone yet. Add one from the join file or bind it over the radio."
    } else {
        "Configure the WFB receiver and mesh role, then bind to a drone."
    };
    let state = done_or(on.radio_bound || on.radio_ready || live, State::NeedsAction);
    let action = ("Open Ground station", "/ground.html");
    step("ground_receiver", "Ground receiver", state, detail, action)
}

fn display(on: &Inputs<'_>) -> SetupStep {
    let (state, detail) = match item(on, "display") {
        None => (
            State::NeedsAction,
            "Plug a supported SPI LCD to configure local display.",
        ),
        Some(i) if i.state == HardwareState::Ok => (State::Complete, i.detail.as_str()),
        Some(_) if on.display_skipped => (State::Optional, "Display step skipped"),
        Some(i) => (State::NeedsAction, i.detail.as_str()),
    };
    let action = ("Configure display", "/setup?step=display");
    step("display", "Local display", state, detail, action)
}

fn remote_access(on: &Inputs<'_>) -> SetupStep {
    let detail = if on.tunnel_running {
        "Cloudflare tunnel is running."
    } else {
        "Optional — reach this device beyond the LAN via a Cloudflare tunnel."
    };
    let state = done_or(on.tunnel_running, State::Optional);
    let action = ("Open Remote access", "/remote.html");
    step("remote_access", "Remote access", state, detail, action)
}

fn finish(on: &Inputs<'_>) -> SetupStep {
    let state = done_or(on.fc_connected || on.video_running, State::Optional);
    let (action, detail) = if on.mission_control.is_empty() {
        (
            "",
            "Open Mission Control on your computer once telemetry or video is ready",
        )
    } else {
        (
            "Open Mission Control",
            "Open Mission Control when local telemetry or video is ready",
        )
    };
    step(
        "finish",
        "Finish",
        state,
        detail,
        (action, on.mission_control),
    )
}

/// Downgrade the deferred steps: a skipped step no longer blocks.
pub fn defer(steps: &mut [SetupStep], skipped: &BTreeSet<String>) {
    for step in steps {
        if step.state == State::NeedsAction && skipped.contains(&step.id) {
            step.state = State::Optional;
        }
    }
}

/// The share of steps complete now or ever, in whole percent.
pub fn percent(steps: &[SetupStep], ever: &BTreeSet<String>) -> i64 {
    let done = steps
        .iter()
        .filter(|s| s.state == State::Complete || ever.contains(&s.id))
        .count();
    if steps.is_empty() {
        return 100;
    }
    (done as f64 * 100.0 / steps.len() as f64).round_ties_even() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hardware(items: &[(&str, bool, HardwareState)]) -> HardwareCheckStatus {
        HardwareCheckStatus {
            profile: String::new(),
            ground_role: String::new(),
            items: items
                .iter()
                .map(|(id, required, state)| HardwareCheckItem {
                    id: id.to_string(),
                    required: *required,
                    state: *state,
                    detail: format!("{id} detail."),
                    fix_hint: "Fix it.".into(),
                    ..HardwareCheckItem::default()
                })
                .collect(),
            last_run: String::new(),
        }
    }

    fn idle<'a>(profile: &'a str, hardware: &'a HardwareCheckStatus) -> Inputs<'a> {
        Inputs {
            profile,
            profile_confirmed: true,
            network_up: true,
            fc_connected: false,
            video_running: false,
            tunnel_running: false,
            region: None,
            hardware,
            display_skipped: false,
            radio_bound: false,
            radio_ready: false,
            ground_video: false,
            mission_control: "https://gcs.example.com",
        }
    }

    fn state(steps: &[SetupStep], id: &str) -> State {
        steps.iter().find(|s| s.id == id).unwrap().state
    }

    fn ids(steps: &[SetupStep]) -> String {
        let ids: Vec<&str> = steps.iter().map(|s| s.id.as_str()).collect();
        ids.join(" ")
    }

    #[test]
    fn a_fully_wired_drone_has_nothing_left_to_do() {
        let hw = hardware(&[("fc", true, HardwareState::Ok)]);
        let steps = all(&Inputs {
            fc_connected: true,
            video_running: true,
            ..idle("drone", &hw)
        });
        assert_eq!(
            ids(&steps),
            "welcome profile region hardware_check mavlink video remote_access finish"
        );
        assert!(steps.iter().all(|s| s.state != State::NeedsAction));
        assert_eq!(state(&steps, "region"), State::Optional);
    }

    #[test]
    fn a_ground_station_gets_the_receiver_and_a_display() {
        let hw = hardware(&[("display", false, HardwareState::Unknown)]);
        let mut on = idle("ground_station", &hw);
        let steps = all(&on);
        assert_eq!(
            ids(&steps),
            "welcome profile region hardware_check video ground_receiver display \
             remote_access finish"
        );
        assert_eq!(state(&steps, "ground_receiver"), State::NeedsAction);
        assert_eq!(state(&steps, "display"), State::NeedsAction);
        // Its own key and no drone yet: nothing is wrong and nothing is left
        // to do on the station.
        on.radio_ready = true;
        let steps = all(&on);
        assert_eq!(state(&steps, "ground_receiver"), State::Complete);
        let step = steps.iter().find(|s| s.id == "ground_receiver").unwrap();
        assert!(step.detail.starts_with("Ready, no drone yet"));
        on.radio_ready = false;
        // Bound and serving: done without a camera of its own.
        on.radio_bound = true;
        on.ground_video = true;
        on.display_skipped = true;
        let steps = all(&on);
        assert_eq!(state(&steps, "ground_receiver"), State::Complete);
        assert_eq!(state(&steps, "video"), State::Complete);
        assert_eq!(state(&steps, "display"), State::Optional);
    }

    #[test]
    fn an_msp_controller_completes_the_flight_controller_step() {
        let ok = hardware(&[("fc", true, HardwareState::Ok)]);
        assert_eq!(state(&all(&idle("drone", &ok)), "mavlink"), State::Complete);
        let silent = hardware(&[("fc", true, HardwareState::Warning)]);
        let steps = all(&idle("drone", &silent));
        let fc = steps.iter().find(|s| s.id == "mavlink").unwrap();
        assert_eq!(fc.state, State::NeedsAction);
        assert_eq!(fc.detail, "fc detail. Fix it.");
        assert_eq!(state(&steps, "hardware_check"), State::NeedsAction);
    }

    #[test]
    fn a_detected_camera_is_acknowledged_before_video_runs() {
        let hw = hardware(&[("camera", true, HardwareState::Ok)]);
        let steps = all(&idle("drone", &hw));
        let video = steps.iter().find(|s| s.id == "video").unwrap();
        assert_eq!(video.state, State::NeedsAction);
        assert!(video.detail.starts_with("Camera detected"));
    }

    #[test]
    fn an_unconfirmed_profile_and_no_network_need_the_operator() {
        let hw = hardware(&[]);
        let steps = all(&Inputs {
            profile_confirmed: false,
            network_up: false,
            region: Some("DE"),
            ..idle("auto", &hw)
        });
        assert_eq!(state(&steps, "welcome"), State::NeedsAction);
        assert_eq!(state(&steps, "profile"), State::NeedsAction);
        assert_eq!(state(&steps, "region"), State::Complete);
    }

    #[test]
    fn a_deferred_step_stops_blocking_and_progress_never_drops() {
        let hw = hardware(&[]);
        let mut steps = all(&idle("drone", &hw));
        let set = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        defer(&mut steps, &set(&["video", "welcome"]));
        assert_eq!(state(&steps, "video"), State::Optional);
        // A complete step is never downgraded.
        assert_eq!(state(&steps, "welcome"), State::Complete);
        let now = percent(&steps, &set(&[]));
        assert_eq!(now, 38);
        assert!(percent(&steps, &set(&["mavlink"])) > now);
    }
}
