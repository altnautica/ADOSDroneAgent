//! `pilot.v1` messages on the ground station's relay socket (`/run/ados/pilot.sock`).
//! The framing is `ados_protocol::pilot`'s; this module builds and reads the
//! message bodies. Every body names the drone it is for, by its device id, in `target_device` and this
//! station's pad in `sid`, so a drone watches the pad's silence apart from any
//! other surface's.

use std::sync::LazyLock;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use ados_protocol::pilot::PilotWireError;

/// The `src` this daemon writes.
pub const SRC: &str = "gs-native";

/// The pad's instance id. It is this station's, not the process's: to a drone in
/// flight a new id is another pad, and the one before it a lost one, so it stays
/// the same when the service restarts.
pub fn sid() -> &'static str {
    static SID: LazyLock<String> =
        LazyLock::new(|| match ados_protocol::identity::device_id(None) {
            id if id.is_empty() => format!("pad-{:08x}{:08x}", new_session(), new_session()),
            id => format!("pad-{id}"),
        });
    &SID
}

/// The msgpack body of a message.
pub fn encode(msg: &Value) -> Result<Vec<u8>, PilotWireError> {
    rmp_serde::to_vec_named(msg).map_err(|e| PilotWireError::Encode(e.to_string()))
}

pub async fn write_msg<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    msg: &Value,
) -> Result<(), PilotWireError> {
    ados_protocol::pilot::write_msg(w, &encode(msg)?).await
}

/// The next message decoded as JSON, `None` on a clean EOF. Not cancel-safe:
/// run it in a task of its own, never as a `select!` branch.
pub async fn read_msg<R: AsyncReadExt + Unpin>(r: &mut R) -> Result<Option<Value>, PilotWireError> {
    let Some(body) = ados_protocol::pilot::read_msg(r).await? else {
        return Ok(None);
    };
    rmp_serde::from_slice(&body)
        .map(Some)
        .map_err(|e| PilotWireError::Malformed {
            op: "?".into(),
            err: e.to_string(),
        })
}

pub fn input(
    session: u32,
    seq: u32,
    t_ms: u64,
    axes: [f32; 4],
    buttons: u32,
    target: &str,
) -> Value {
    json!({"op":"input","src":SRC,"sid":sid(),"session":session,"seq":seq,"t_ms":t_ms,"axes":axes,"buttons":buttons,"target_device":target})
}

pub fn release(session: u32, target: &str) -> Value {
    json!({"op":"release","src":SRC,"sid":sid(),"session":session,"target_device":target})
}

/// The pad leaves a drone on purpose. The drone ends its watch of the pad only
/// when another surface flies it by now, or it is disarmed.
pub fn bye(target: &str) -> Value {
    json!({"op":"bye","src":SRC,"sid":sid(),"target_device":target})
}

/// The pilot `action` name of a binding action. The spec's `rth_cancel`
/// binding (PS during RTH) cancels to a hold, which is the pilot's `pause`;
/// the pilot's own `rth_cancel` only cancels a low-battery countdown.
pub fn pilot_action(binding_action: &str) -> &str {
    if binding_action == "rth_cancel" {
        "pause"
    } else {
        binding_action
    }
}

/// A pilot action; `id` names the press, for the drone's echo of it.
pub fn action(name: &str, id: &str, target: &str) -> Value {
    json!({"op":"action","name":name,"src":SRC,"sid":sid(),"id":id,"target_device":target})
}

pub fn subscribe(target: &str) -> Value {
    json!({"op":"subscribe","src":SRC,"sid":sid(),"target_device":target})
}

/// A fresh, non-zero input session id.
pub fn new_session() -> u32 {
    loop {
        let mut b = [0u8; 4];
        let _ = getrandom::fill(&mut b);
        let s = u32::from_le_bytes(b);
        if s != 0 {
            return s;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_round_trip_and_decode_as_pilot_requests() {
        let drone = "drone-0003";
        let msg = input(7, 3, 1234, [0.5, -1.0, 0.0, 0.25], 0b101, drone);
        let mut buf = Vec::new();
        write_msg(&mut buf, &msg).await.unwrap();
        let pause = action(pilot_action("rth_cancel"), "a1", drone);
        write_msg(&mut buf, &pause).await.unwrap();
        let mut r = &buf[..];
        let back = read_msg(&mut r).await.unwrap().unwrap();
        assert_eq!(back["op"], "input");
        assert_eq!(back["src"], "gs-native");
        assert_eq!(back["axes"][1], -1.0);
        assert_eq!(back["buttons"], 5);
        // The pilot's own decoder accepts the bodies and reads the drone.
        let (release, bye) = (release(7, drone), bye(drone));
        for m in [&msg, &pause, &release, &bye, &subscribe(drone)] {
            let f = ados_protocol::pilot::decode_client(&encode(m).unwrap()).unwrap();
            assert_eq!(f.target_device.as_deref(), Some(drone), "{m}");
            assert_eq!(f.sid.as_deref(), Some(sid()), "{m}");
        }
        assert_eq!(read_msg(&mut r).await.unwrap().unwrap()["name"], "pause");
        assert!(read_msg(&mut r).await.unwrap().is_none());
    }

    #[test]
    fn sessions_are_non_zero() {
        assert!((0..100).all(|_| new_session() != 0));
    }
}
