//! The ground-station daemons' command sockets.

use serde_json::{json, Map, Value};

use super::{command_set, refusal, CommandError};

command_set! {
    /// `groundlink-cmd.sock`: pairing keys, the mesh gateway, the uplink and
    /// the radio groups.
    GroundlinkCommand, tag = "op" {
        /// Persist and apply the batman gateway mode.
        "set_gateway_preference" => SetGatewayPreference {
            /// `auto`, `pinned` or `off`.
            mode: String,
            pinned_mac: String,
        },
        /// Install a pairing key blob.
        "pair_keypair" => PairKeypair { blob_b64: String, peer_device_id: String },
        /// Drop the pairing.
        "unpair" => Unpair {},
        /// An approved phone takes the fleet uplink.
        "uplink_take" => UplinkTake {
            holder_device_id: String,
            holder_name: String,
            /// The fingerprint of the phone's approved key.
            phone_key: String,
            /// Where the box asks the phone to stop transmitting.
            yield_url: String,
        },
        /// The holding phone gives the uplink back.
        "uplink_give_back" => UplinkGiveBack { holder_device_id: String, phone_key: String },
        /// The operator takes the uplink back from the phone.
        "uplink_take_back" => UplinkTakeBack {
            /// The holder that was told, if one was found.
            phone_key: String,
            /// The phone confirmed that it stopped.
            phone_confirmed: bool,
        },
        /// Who holds the uplink.
        "uplink_status" => UplinkStatus {},
        /// Get another radio group ready to take a drone over.
        "group_move_begin" => GroupMoveBegin {
            slot: u8,
            /// The group the drone goes to.
            to: String,
        },
        /// The drone was told to change channel.
        "group_move_told" => GroupMoveTold {
            slot: u8,
            /// By when it has decided which channel it stays on, in unix
            /// milliseconds.
            settles_at_ms: u64,
        },
        /// Forget the move: the drone was not told, or it was not in the end.
        "group_move_end" => GroupMoveEnd { slot: u8 },
    }
}

command_set! {
    /// `pairing.sock`: the mesh join window. On the wire the fields sit in an
    /// `args` object beside `op` ([`PairingCommand::to_wire`]).
    PairingCommand, tag = "op" {
        /// Open the join window.
        "open_window" => OpenWindow { duration_s: i64 },
        /// Close the join window.
        "close_window" => CloseWindow {},
        /// Whether the join window is open.
        "is_window_open" => IsWindowOpen {},
        /// The window with its pending requests and approvals.
        "snapshot" => Snapshot {},
        /// Admit a pending relay.
        "approve" => Approve { device_id: String },
        /// Eject a relay.
        "revoke" => Revoke { device_id: String },
        /// Join another receiver's mesh.
        "join" => Join { code: String, receiver_host: String, receiver_port: u16 },
    }
}

impl PairingCommand {
    /// The `{"op", "args"}` request.
    pub fn to_wire(&self) -> Value {
        let mut args = match serde_json::to_value(self) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        let op = args.remove("op");
        json!({"op": op, "args": args})
    }

    /// The command `op` names, with its fields from `args`.
    pub fn from_args(op: &str, args: &Map<String, Value>) -> Result<Self, CommandError> {
        let mut flat = args.clone();
        flat.insert("op".into(), op.into());
        serde_json::from_value(Value::Object(flat))
            .map_err(|e| refusal::<Self>(Some(op.to_string()), e))
    }
}

command_set! {
    /// `hid-cmd.sock`: the native controller daemon.
    HidCommand, tag = "op" {
        /// Pin the primary gamepad.
        "set_primary" => SetPrimary { device_id: String },
        /// The primary gamepad.
        "get_primary" => GetPrimary {},
        /// Unpin the primary gamepad.
        "clear_primary" => ClearPrimary {},
        /// Replace the binding document.
        "set_bindings" => SetBindings { doc: Value },
        /// Replace the RC transmitter settings.
        "set_rc" => SetRc { rc: Value },
    }
}

command_set! {
    /// `pic.sock`: the pilot-in-command arbiter.
    PicCommand, tag = "op" {
        /// Take the command.
        "claim" => Claim { client_id: String, confirm_token: String, force: bool },
        /// Give the command up.
        "release" => Release { client_id: String },
        /// Who holds the command.
        "get_state" => GetState {},
        /// Mint the token that confirms a transfer.
        "confirm_token" => ConfirmToken { client_id: String },
        /// Keep a claim alive.
        "heartbeat" => Heartbeat { client_id: String },
        /// The holder is gone.
        "disconnect" => Disconnect { client_id: String },
        /// A gamepad was attached.
        "gamepad_connected" => GamepadConnected {
            device_id: String,
            /// The client the automatic claim runs under.
            client_id_hint: String,
        },
        /// Stream the arbiter's state changes on this connection.
        "subscribe" => Subscribe {},
        /// Stream the front-panel button presses on this connection.
        "subscribe_buttons" => SubscribeButtons {},
    }
}

command_set! {
    /// `buttons.sock`: the front-panel button stream.
    ButtonsCommand, tag = "op" {
        /// Stream the presses on this connection.
        "subscribe" => Subscribe {},
        /// Feed one synthetic edge to the classifier (test hosts only).
        "inject" => Inject {
            /// The GPIO number of the button.
            pin: u32,
            /// `press` or `release`.
            edge: String,
            /// The edge's monotonic time.
            ts_ms: u64,
        },
    }
}

command_set! {
    /// `crsf-cmd.sock`: the RC lane.
    CrsfCommand, tag = "op" {
        /// The lane and its modules.
        "status" => Status {},
        /// Inject a full channel set.
        "set_channels" => SetChannels {
            channels: Vec<u16>,
            ttl_ms: u64,
            client_id: String,
            /// The attestation that turns `client_id` into an identity.
            client_ticket: String,
            module: String,
        },
        /// Inject one channel.
        "set_channel" => SetChannel {
            index: usize,
            value: u16,
            ttl_ms: u64,
            client_id: String,
            /// The attestation that turns `client_id` into an identity.
            client_ticket: String,
            module: String,
        },
        /// Queue a module parameter write.
        "param_write" => ParamWrite { field_index: u8, data: Vec<u8> },
    }
}

command_set! {
    /// `tunnel-config-cmd.sock`: configuration over the radio.
    TunnelCommand, tag = "op" {
        /// The channel's state.
        "status" => Status {},
        /// Send one config request to the drone.
        "config_request" => ConfigRequest { request: Value, timeout_ms: u64 },
    }
}
