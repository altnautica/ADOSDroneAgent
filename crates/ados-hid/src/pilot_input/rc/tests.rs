use std::collections::BTreeMap;

use serde::Deserialize;

use super::*;

const GOLDEN: &str = include_str!("../../../../../web-shared/src/cockpit-spec/rc-golden.json");

#[derive(Deserialize)]
struct Golden {
    tolerance: f32,
    kill_hold_ms: u64,
    axes_cases: Vec<AxesCase>,
    switch_cases: Vec<SwitchCase>,
    settings_cases: Vec<SettingsCase>,
}

#[derive(Deserialize)]
struct AxesCase {
    name: String,
    settings: RcSettings,
    channels: Vec<f32>,
    out: [f32; 4],
}

#[derive(Deserialize)]
struct SwitchCase {
    name: String,
    settings: RcSettings,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    t_ms: u64,
    channels: BTreeMap<String, f32>,
    thr: f32,
    expect: Vec<Expect>,
    arm_block: Option<String>,
}

#[derive(Deserialize)]
struct Expect {
    name: String,
    held_ms: u64,
}

#[derive(Deserialize)]
struct SettingsCase {
    settings: RcSettings,
    error: Option<String>,
}

fn golden() -> Golden {
    serde_json::from_str(GOLDEN).expect("rc-golden.json parses")
}

#[test]
fn golden_axes() {
    let g = golden();
    for c in g.axes_cases {
        let mut ch = [-1.0f32; RC_CHANNELS];
        ch[..c.channels.len()].copy_from_slice(&c.channels);
        let out = rc_axes(&ch, &c.settings);
        for (have, want) in out.iter().zip(c.out) {
            assert!(
                (have - want).abs() <= g.tolerance,
                "{}: {out:?} vs {:?}",
                c.name,
                c.out
            );
        }
    }
}

#[test]
fn golden_switches() {
    let g = golden();
    for c in g.switch_cases {
        let mut sw = RcSwitches::default();
        let mut ch = [-1.0f32; RC_CHANNELS];
        for step in c.steps {
            for (n, v) in &step.channels {
                ch[n.parse::<usize>().expect("channel number") - 1] = *v;
            }
            let t = sw.tick(&ch, step.thr, &c.settings, g.kill_hold_ms, step.t_ms);
            let have: Vec<(&str, u64)> = t.actions.iter().map(|a| (a.name, a.held_ms)).collect();
            let want: Vec<(&str, u64)> = step
                .expect
                .iter()
                .map(|e| (e.name.as_str(), e.held_ms))
                .collect();
            assert_eq!(have, want, "{} at t{}", c.name, step.t_ms);
            assert_eq!(
                t.arm_block,
                step.arm_block.as_deref(),
                "{} at t{}",
                c.name,
                step.t_ms
            );
        }
    }
}

#[test]
fn golden_settings() {
    for c in golden().settings_cases {
        assert_eq!(c.settings.validate().err(), c.error, "{:?}", c.settings);
    }
}

#[test]
fn defaults_come_from_the_spec_and_validate() {
    let d = RcSettings::default();
    assert_eq!(d.channel_order, "AETR");
    assert_eq!(d.arm_channel, Some(5));
    assert_eq!(d.validate(), Ok(()));
}

#[test]
fn rc_transmitter_ids() {
    assert!(is_rc_transmitter(0x1209, 0x4f54));
    assert!(is_rc_transmitter_id("usb:1209:4f54:event5"));
    assert!(!is_rc_transmitter_id("usb:054c:09cc:event3"));
    assert!(!is_rc_transmitter_id("garbage"));
    assert!(!is_rc_transmitter_id("usb:1209"));
}

#[test]
fn channels_from_raw_maps_axes_and_buttons() {
    use crate::pilot_input::pad::{AbsAxis, RawPad};
    let mut raw = RawPad::default();
    raw.abs.insert(
        2,
        AbsAxis {
            value: 2047,
            min: 0,
            max: 2047,
        },
    );
    raw.keys.insert(305);
    raw.keys.insert(704);
    let ch = channels_from_raw(&raw);
    assert_eq!(ch[0], 0.0, "a missing axis reads centred");
    assert_eq!(ch[2], 1.0);
    assert_eq!(ch[8], -1.0);
    assert_eq!(ch[9], 1.0, "CH10 is the second button code");
    assert_eq!(ch[24], 1.0, "CH25 is the first trigger-happy code");
}
