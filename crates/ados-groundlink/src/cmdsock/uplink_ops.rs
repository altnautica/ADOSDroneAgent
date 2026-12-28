//! The uplink ops of the command socket: `uplink_take`, `uplink_give_back`,
//! `uplink_take_back` and `uplink_status`. The LAN route authenticates the
//! caller (an approved phone, or the box's own operator) and forwards here;
//! this side applies the transition against the process's uplink.

use ados_protocol::commands::GroundlinkCommand;
use serde_json::Value;

use crate::uplink::ops::{self, TakeContext, TakeRequest};
use crate::uplink::{uplink, Uplink};

/// A parsed uplink op.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum UplinkCommand {
    Take(TakeRequest),
    GiveBack {
        holder_device_id: String,
        phone_key: String,
    },
    TakeBack {
        /// The phone key of the holder the route told, if it found one.
        phone_key: Option<String>,
        phone_confirmed: bool,
    },
    Status,
}

/// Check an uplink op's fields: the command, or its terminal refusal.
pub(super) fn validate(cmd: GroundlinkCommand) -> Result<UplinkCommand, Value> {
    let bad = |detail: &str| Err(ops::refusal("E_BAD_REQUEST", detail));
    const NO_HOLDER: &str = "The request is missing holder_device_id or phone_key.";
    match cmd {
        GroundlinkCommand::UplinkTake {
            holder_device_id,
            holder_name,
            phone_key,
            yield_url,
        } => {
            let (Some(holder_device_id), Some(phone_key)) =
                (holder_device_id, phone_key.filter(|k| !k.is_empty()))
            else {
                return bad(NO_HOLDER);
            };
            let holder_name = holder_name
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| holder_device_id.clone());
            Ok(UplinkCommand::Take(TakeRequest {
                holder_device_id,
                holder_name,
                phone_key,
                yield_url: yield_url.filter(|u| !u.is_empty()),
            }))
        }
        GroundlinkCommand::UplinkGiveBack {
            holder_device_id: Some(holder_device_id),
            phone_key: Some(phone_key),
        } => Ok(UplinkCommand::GiveBack {
            holder_device_id,
            phone_key,
        }),
        GroundlinkCommand::UplinkGiveBack { .. } => bad(NO_HOLDER),
        GroundlinkCommand::UplinkTakeBack {
            phone_key,
            phone_confirmed,
        } => Ok(UplinkCommand::TakeBack {
            phone_key: phone_key.filter(|k| !k.is_empty()),
            phone_confirmed: phone_confirmed.unwrap_or(false),
        }),
        GroundlinkCommand::UplinkStatus {} => Ok(UplinkCommand::Status),
        GroundlinkCommand::SetGatewayPreference { .. }
        | GroundlinkCommand::PairKeypair { .. }
        | GroundlinkCommand::Unpair {}
        | GroundlinkCommand::GroupMoveBegin { .. }
        | GroundlinkCommand::GroupMoveTold { .. }
        | GroundlinkCommand::GroupMoveEnd { .. } => bad("The request is not an uplink operation."),
    }
}

/// Apply an uplink op to the process's uplink.
pub(super) async fn apply(cmd: UplinkCommand, direct_role: bool) -> Value {
    apply_on(uplink(), cmd, || TakeContext {
        bind_active: ados_link_model::bind_state::bind_active(),
        direct_role,
        several_groups: crate::groups::board().several(),
    })
    .await
}

/// Serve one uplink op against `u`; `take_context` is read only for a take.
pub async fn dispatch_on(
    u: &Uplink,
    cmd: GroundlinkCommand,
    take_context: impl FnOnce() -> TakeContext,
) -> Value {
    match validate(cmd) {
        Ok(cmd) => apply_on(u, cmd, take_context).await,
        Err(reply) => reply,
    }
}

async fn apply_on(
    u: &Uplink,
    cmd: UplinkCommand,
    take_context: impl FnOnce() -> TakeContext,
) -> Value {
    match cmd {
        UplinkCommand::Take(req) => ops::take(u, req, take_context()).await,
        UplinkCommand::GiveBack {
            holder_device_id,
            phone_key,
        } => ops::give_back(u, &holder_device_id, &phone_key).await,
        UplinkCommand::TakeBack {
            phone_key,
            phone_confirmed,
        } => ops::take_back(u, phone_key.as_deref(), phone_confirmed).await,
        UplinkCommand::Status => ops::status(u),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(line: &[u8]) -> Result<UplinkCommand, Value> {
        validate(ados_protocol::commands::parse(line).unwrap())
    }

    #[test]
    fn another_op_is_refused_rather_than_applied() {
        let refused = validate(GroundlinkCommand::Unpair {}).unwrap_err();
        assert_eq!(refused["error"], json!("E_BAD_REQUEST"));
    }

    #[test]
    fn a_take_carries_the_holder_the_key_and_the_yield_address() {
        let got = parse(
            br#"{"op":"uplink_take","holder_device_id":"a1b2c3d4e5f6","holder_name":"Pixel","phone_key":"AB12-CD34-EF56-7890","yield_url":"http://192.168.1.40:47811/uplink/yield"}"#,
        );
        assert_eq!(
            got,
            Ok(UplinkCommand::Take(TakeRequest {
                holder_device_id: "a1b2c3d4e5f6".into(),
                holder_name: "Pixel".into(),
                phone_key: "AB12-CD34-EF56-7890".into(),
                yield_url: Some("http://192.168.1.40:47811/uplink/yield".into()),
            }))
        );
    }

    #[test]
    fn a_take_without_a_name_is_named_by_its_device_id() {
        let got = parse(br#"{"op":"uplink_take","holder_device_id":"a1b2","phone_key":"k"}"#);
        match got {
            Ok(UplinkCommand::Take(t)) => assert_eq!(t.holder_name, "a1b2"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_take_or_give_back_without_the_phone_key_is_refused() {
        for line in [
            br#"{"op":"uplink_take","holder_device_id":"a1b2"}"#.as_slice(),
            br#"{"op":"uplink_give_back","holder_device_id":"a1b2"}"#.as_slice(),
        ] {
            match parse(line) {
                Err(v) => assert_eq!(v["error"], json!("E_BAD_REQUEST")),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn take_back_and_status_parse() {
        assert_eq!(
            parse(br#"{"op":"uplink_take_back","phone_key":"FP-1","phone_confirmed":true}"#),
            Ok(UplinkCommand::TakeBack {
                phone_key: Some("FP-1".into()),
                phone_confirmed: true
            })
        );
        assert_eq!(
            parse(br#"{"op":"uplink_take_back","phone_key":null,"phone_confirmed":false}"#),
            Ok(UplinkCommand::TakeBack {
                phone_key: None,
                phone_confirmed: false
            })
        );
        assert_eq!(
            parse(br#"{"op":"uplink_status"}"#),
            Ok(UplinkCommand::Status)
        );
    }
}
