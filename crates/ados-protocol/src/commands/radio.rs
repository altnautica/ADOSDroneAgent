//! The radio service's command sockets.

use super::command_set;

command_set! {
    /// `radio-aux.sock`: the additive aux transmit/receive pair.
    AuxCommand, tag = "op" {
        /// Bring the aux pair up.
        "open" => Open {},
        /// Take the aux pair down.
        "close" => Close {},
        /// Whether the aux pair is up.
        "status" => Status {},
        /// Radiate one datagram.
        "send" => Send {
            /// The datagram, already aux-framed.
            frame: Vec<u8>,
        },
        /// Hand an inbound application payload to the subscribers.
        "publish" => Publish {
            /// The aux channel the payload arrived on.
            channel: u8,
            /// The application bytes without the aux frame header.
            payload: Vec<u8>,
        },
        /// Stream the inbound application payloads on this connection.
        "subscribe" => Subscribe {},
    }
}

command_set! {
    /// `wfb-cmd.sock`: the data plane's live tuning.
    WfbCommand, tag = "op" {
        /// The erasure-coding ratio.
        "set_fec" => SetFec { fec_k: u8, fec_n: u8 },
        /// The modulation index.
        "set_mcs" => SetMcs { mcs_index: u8 },
        /// The transmit power.
        "set_tx_power" => SetTxPower { tx_power_dbm: i8 },
        /// Hand the trio to the adaptive controller, or pin it.
        "set_tier" => SetTier {
            /// `auto` or `manual`; `manual` needs the trio.
            mode: String,
            mcs_index: u8,
            fec_k: u8,
            fec_n: u8,
        },
        /// Apply a named link preset's trio.
        "set_preset" => SetPreset { preset: String },
        /// The live trio and the controller state.
        "status" => Status {},
    }
}

command_set! {
    /// `radio-cmd.sock`: the coordinated channel hop.
    RadioCommand, tag = "op" {
        /// Hop both ends to a WFB channel.
        "hop" => Hop { channel: u8 },
        /// Go to another channel of the ground station, which does not follow.
        "move" => Move { channel: u8 },
        /// The operating channel.
        "status" => Status {},
    }
}
