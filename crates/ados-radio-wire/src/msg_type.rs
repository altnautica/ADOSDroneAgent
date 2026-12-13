//! Message type bytes.
#![allow(missing_docs)]

pub const HELLO: u8 = 0x01;
pub const HELLO_ACK: u8 = 0x02;
pub const LIST_ADAPTERS: u8 = 0x10;
pub const ADAPTER_LIST: u8 = 0x11;
pub const OPEN_ADAPTER: u8 = 0x12;
pub const OPEN_ACK: u8 = 0x13;
pub const CLOSE_ADAPTER: u8 = 0x14;
pub const SET_CHANNEL: u8 = 0x20;
pub const SET_TX_POWER: u8 = 0x21;
pub const TX_POWER_ACK: u8 = 0x22;
pub const SET_REGULATORY: u8 = 0x23;
pub const SET_CCA: u8 = 0x24;
pub const SURVEY: u8 = 0x26;
pub const SURVEY_RESULT: u8 = 0x27;
pub const OK: u8 = 0x2F;
pub const TX: u8 = 0x30;
pub const RX: u8 = 0x40;
pub const SUBSCRIBE_RX: u8 = 0x41;
pub const GET_STATS: u8 = 0x50;
pub const STATS: u8 = 0x51;
pub const GET_TSF: u8 = 0x60;
pub const TSF: u8 = 0x61;
pub const EVENT: u8 = 0x70;
pub const ERROR: u8 = 0x7F;
