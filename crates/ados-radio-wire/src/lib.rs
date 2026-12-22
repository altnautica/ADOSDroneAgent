#![doc = include_str!("../README.md")]
#![warn(missing_docs)]

mod codec;
mod decode;

pub use codec::{decode, decode_bytes, encode, try_encode};

use bytes::Bytes;

/// Protocol version carried in `Hello` and `HelloAck`.
pub const PROTO_VERSION: u16 = 2;

/// Largest accepted value of the `u32` length prefix (type byte plus payload).
pub const MAX_FRAME_LEN: u32 = 64 * 1024;

/// Bytes matched by a receive subscription: the start of the 802.11 header.
pub const RX_MATCH_LEN: usize = 24;

/// `Tx` flag: short guard interval.
pub const TX_FLAG_SGI: u16 = 1 << 0;
/// `Tx` flag: LDPC coding.
pub const TX_FLAG_LDPC: u16 = 1 << 1;
/// `Tx` flag: STBC.
pub const TX_FLAG_STBC: u16 = 1 << 2;
/// `Tx` flag: the frame goes ahead of queued bulk frames. A daemon that does
/// not know the flag ignores it and sends the frame in order.
pub const TX_FLAG_PRIORITY: u16 = 1 << 3;

/// `Rx` flag: frame check sequence was valid.
pub const RX_FLAG_CRC_OK: u8 = 1 << 0;
/// `Rx` flag: LDPC coded.
pub const RX_FLAG_LDPC: u8 = 1 << 1;
/// `Rx` flag: STBC.
pub const RX_FLAG_STBC: u8 = 1 << 2;
/// `Rx` flag: short guard interval.
pub const RX_FLAG_SGI: u8 = 1 << 3;

/// Message type bytes.
pub mod msg_type;

/// Decode and strict-encode failures.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    /// The buffer ends before the frame does; read more and retry.
    #[error("incomplete frame: need {needed} more bytes")]
    Incomplete {
        /// Minimum number of further bytes required.
        needed: usize,
    },
    /// The length prefix exceeds [`MAX_FRAME_LEN`] or the frame would.
    #[error("frame length {0} exceeds the maximum")]
    Oversize(usize),
    /// The type byte names no known message.
    #[error("unknown message type 0x{0:02x}")]
    UnknownType(u8),
    /// A string field is not valid UTF-8.
    #[error("string field is not valid UTF-8")]
    BadUtf8,
    /// A string field is longer than 255 bytes (strict encode only).
    #[error("string field longer than 255 bytes")]
    StringTooLong,
    /// An enumerated or boolean field holds an undefined value.
    #[error("field {field} has invalid value {value}")]
    BadValue {
        /// Field name.
        field: &'static str,
        /// Raw value seen.
        value: i32,
    },
    /// The frame's payload is shorter or longer than its message needs.
    #[error("payload length does not match message type 0x{0:02x}")]
    BadLength(u8),
    /// A count does not fit its `u8` field (strict encode only).
    #[error("list too long for a u8 count")]
    TooMany,
}

/// Adapter state in `AdapterList`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterState {
    /// Not opened by any client.
    Free = 0,
    /// Opened.
    Open = 1,
    /// Faulted.
    Error = 2,
}

/// One adapter in `AdapterList`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterInfo {
    /// Daemon-assigned adapter id.
    pub id: u32,
    /// USB vendor id.
    pub vid: u16,
    /// USB product id.
    pub pid: u16,
    /// Stable USB topology path.
    pub bus_path: String,
    /// USB serial string, empty if none.
    pub serial: String,
    /// Front-end (RFE) type read from the chip.
    pub rfe: u8,
    /// Current state.
    pub state: AdapterState,
}

/// Firmware image selected at open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FwKind {
    /// Standard image.
    Normal = 0,
    /// Narrowband (10 MHz) image.
    TenMhz = 1,
}

/// Adapter capabilities returned by `OpenAck`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Caps {
    /// Can transmit at 5 GHz.
    pub tx_5g: bool,
    /// Can transmit at 2.4 GHz.
    pub tx_2g: bool,
    /// Can receive at 2.4 GHz.
    pub rx_2g: bool,
    /// Supported widths, bit 0..4 = 5/10/20/40/80 MHz.
    pub widths: u8,
    /// LDPC supported.
    pub ldpc: bool,
    /// STBC supported.
    pub stbc: bool,
    /// Maximum spatial streams.
    pub max_nss: u8,
    /// Minimum transmit power, quarter dBm.
    pub tx_qdbm_min: i16,
    /// Maximum transmit power, quarter dBm.
    pub tx_qdbm_max: i16,
    /// Typical retune time, microseconds.
    pub hop_us_typ: u32,
}

/// Secondary channel offset for 40/80 MHz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecOffset {
    /// Secondary below primary (-1).
    Below = -1,
    /// No secondary (0).
    None = 0,
    /// Secondary above primary (+1).
    Above = 1,
}

/// Regulatory mode for `SetRegulatory`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegMode {
    /// No limit table applied.
    Unrestricted = 0,
    /// Limits of the given country.
    Pinned = 1,
}

/// Clear-channel assessment mode for `SetCca`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CcaMode {
    /// Standard CCA.
    Normal = 0,
    /// CCA disabled.
    Disabled = 1,
}

/// PHY rate family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateKind {
    /// Legacy OFDM/CCK; `rate` is in 500 kbit/s units.
    Legacy = 0,
    /// HT; `rate` is the MCS index.
    Ht = 1,
    /// VHT; `rate` is the MCS index, `nss` the stream count.
    Vht = 2,
}

/// Transmit request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxMsg {
    /// Adapter id.
    pub id: u32,
    /// `TX_FLAG_*` bits.
    pub flags: u16,
    /// Rate family.
    pub rate_kind: RateKind,
    /// Rate value (see [`RateKind`]).
    pub rate: u8,
    /// Spatial streams.
    pub nss: u8,
    /// Channel width, MHz.
    pub width_mhz: u8,
    /// Power offset, quarter dB.
    pub power_offset_qdb: i8,
    /// Channel number, 0 = current.
    pub channel: u8,
    /// Raw 802.11 MPDU.
    pub mpdu: Bytes,
}

/// Received frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RxMsg {
    /// Adapter id.
    pub id: u32,
    /// Chip TSF at reception, microseconds.
    pub tsf_us: u64,
    /// Channel number.
    pub channel: u8,
    /// Channel width, MHz.
    pub width_mhz: u8,
    /// Rate family.
    pub rate_kind: RateKind,
    /// Rate value.
    pub rate: u8,
    /// Spatial streams.
    pub nss: u8,
    /// `RX_FLAG_*` bits.
    pub flags: u8,
    /// Per-chain RSSI, dBm (same length as `snr_db`).
    pub rssi_dbm: Vec<i8>,
    /// Per-chain SNR, dB.
    pub snr_db: Vec<i8>,
    /// Raw 802.11 MPDU.
    pub mpdu: Bytes,
}

/// Adapter counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatsMsg {
    /// Adapter id.
    pub id: u32,
    /// Frames received.
    pub rx_frames: u64,
    /// Frames received with bad FCS.
    pub rx_crc_err: u64,
    /// Frames transmitted.
    pub tx_frames: u64,
    /// Transmit failures and drops.
    pub tx_err: u64,
    /// USB bulk-in errors.
    pub usb_in_err: u64,
    /// USB bulk-out errors.
    pub usb_out_err: u64,
    /// Retunes performed.
    pub retunes: u32,
    /// Duration of the last retune, microseconds.
    pub retune_us_last: u32,
    /// Raw thermal meter reading.
    pub thermal_raw: u8,
}

/// One survey dwell's activity counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SurveyMsg {
    /// Adapter id.
    pub id: u32,
    /// Channel surveyed.
    pub number: u8,
    /// Dwell actually spent, milliseconds.
    pub dwell_ms: u16,
    /// Clear-channel-assessment busy events (energy or preamble detected).
    pub cca: u32,
    /// Detections that failed to decode (false alarms).
    pub false_alarm: u32,
    /// Frames received with a valid checksum.
    pub rx_frames: u32,
}

/// Asynchronous event kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// Adapter removed.
    Unplugged = 0,
    /// Adapter (re)attached.
    Plugged = 1,
    /// Firmware stopped responding.
    FwFault = 2,
    /// Thermal re-lock performed.
    ThermalRelock = 3,
    /// USB endpoint stalled.
    UsbStall = 4,
}

/// Error codes carried in `Error`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum ErrorCode {
    /// No adapter with that id.
    NoSuchAdapter = 1,
    /// Adapter already opened for transmit by another client.
    Busy = 2,
    /// Request not supported by this adapter.
    Unsupported = 3,
    /// USB transfer failed.
    UsbIo = 4,
    /// Chip fault.
    HalFault = 5,
    /// Malformed or out-of-order request.
    BadRequest = 6,
    /// Refused by the regulatory setting.
    RegulatoryRefused = 7,
}

/// One protocol message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// Client greeting.
    Hello {
        /// Client protocol version.
        proto: u16,
        /// Client name.
        client: String,
    },
    /// Daemon greeting reply.
    HelloAck {
        /// Daemon protocol version.
        proto: u16,
        /// Daemon version string.
        daemon_version: String,
    },
    /// Request the adapter list.
    ListAdapters,
    /// Adapter list.
    AdapterList(Vec<AdapterInfo>),
    /// Open an adapter.
    OpenAdapter {
        /// Adapter id.
        id: u32,
        /// Firmware image.
        fw: FwKind,
        /// Enable receive.
        rx: bool,
        /// Enable transmit. Every transmit opener may transmit; the first one
        /// controls the adapter's settings until it closes.
        tx: bool,
    },
    /// Adapter opened.
    OpenAck {
        /// Adapter id.
        id: u32,
        /// Capabilities.
        caps: Caps,
    },
    /// Close an adapter.
    CloseAdapter {
        /// Adapter id.
        id: u32,
    },
    /// Tune.
    SetChannel {
        /// Adapter id.
        id: u32,
        /// Channel number.
        number: u8,
        /// Width, MHz.
        width_mhz: u8,
        /// Secondary offset.
        sec: SecOffset,
        /// Request the fast retune path.
        fast: bool,
    },
    /// Set transmit power.
    SetTxPower {
        /// Adapter id.
        id: u32,
        /// Power, quarter dBm.
        qdbm: i16,
    },
    /// Transmit power applied.
    TxPowerAck {
        /// Adapter id.
        id: u32,
        /// Power requested of the chip, quarter dBm.
        applied_qdbm: i16,
        /// Power read back, quarter dBm.
        readback_qdbm: i16,
    },
    /// Set regulatory mode.
    SetRegulatory {
        /// Adapter id.
        id: u32,
        /// Mode.
        mode: RegMode,
        /// ISO country code (ignored when unrestricted).
        country: [u8; 2],
    },
    /// Set CCA mode.
    SetCca {
        /// Adapter id.
        id: u32,
        /// Mode.
        mode: CcaMode,
    },
    /// Dwell on a channel and count its activity (dedicated survey adapters:
    /// the adapter stays on the surveyed channel).
    Survey {
        /// Adapter id.
        id: u32,
        /// Channel number.
        number: u8,
        /// Width, MHz.
        width_mhz: u8,
        /// Dwell, milliseconds.
        dwell_ms: u16,
    },
    /// Activity counted during a survey dwell.
    SurveyResult(SurveyMsg),
    /// Generic success reply.
    Ok {
        /// Type byte of the request being acknowledged.
        request_type: u8,
    },
    /// Transmit a frame.
    Tx(TxMsg),
    /// Subscribe to received frames matching `header & mask == value`.
    SubscribeRx {
        /// Adapter id.
        id: u32,
        /// Mask over the first 24 header bytes; all zero matches everything.
        mask: [u8; RX_MATCH_LEN],
        /// Required value under the mask.
        value: [u8; RX_MATCH_LEN],
    },
    /// Received frame.
    Rx(RxMsg),
    /// Request counters.
    GetStats {
        /// Adapter id.
        id: u32,
    },
    /// Counters.
    Stats(StatsMsg),
    /// Request the chip TSF.
    GetTsf {
        /// Adapter id.
        id: u32,
    },
    /// Chip TSF.
    Tsf {
        /// Adapter id.
        id: u32,
        /// TSF, microseconds.
        tsf_us: u64,
    },
    /// Asynchronous event.
    Event {
        /// Adapter id.
        id: u32,
        /// Kind.
        kind: EventKind,
        /// Kind-specific detail.
        detail: u32,
    },
    /// Request failed.
    Error {
        /// Type byte of the failed request.
        request_type: u8,
        /// Error code.
        code: ErrorCode,
        /// Human-readable message.
        message: String,
    },
}

impl Msg {
    /// The message's type byte.
    pub fn type_byte(&self) -> u8 {
        use msg_type::*;
        match self {
            Msg::Hello { .. } => HELLO,
            Msg::HelloAck { .. } => HELLO_ACK,
            Msg::ListAdapters => LIST_ADAPTERS,
            Msg::AdapterList(_) => ADAPTER_LIST,
            Msg::OpenAdapter { .. } => OPEN_ADAPTER,
            Msg::OpenAck { .. } => OPEN_ACK,
            Msg::CloseAdapter { .. } => CLOSE_ADAPTER,
            Msg::SetChannel { .. } => SET_CHANNEL,
            Msg::SetTxPower { .. } => SET_TX_POWER,
            Msg::TxPowerAck { .. } => TX_POWER_ACK,
            Msg::SetRegulatory { .. } => SET_REGULATORY,
            Msg::SetCca { .. } => SET_CCA,
            Msg::Survey { .. } => SURVEY,
            Msg::SurveyResult(_) => SURVEY_RESULT,
            Msg::Ok { .. } => OK,
            Msg::Tx(_) => TX,
            Msg::SubscribeRx { .. } => SUBSCRIBE_RX,
            Msg::Rx(_) => RX,
            Msg::GetStats { .. } => GET_STATS,
            Msg::Stats(_) => STATS,
            Msg::GetTsf { .. } => GET_TSF,
            Msg::Tsf { .. } => TSF,
            Msg::Event { .. } => EVENT,
            Msg::Error { .. } => ERROR,
        }
    }
}
