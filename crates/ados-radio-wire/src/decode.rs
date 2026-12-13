//! Frame decoder.

use bytes::Bytes;

use crate::msg_type as t;
use crate::*;

pub(crate) fn decode_with(
    buf: &[u8],
    mut mpdu: impl FnMut(std::ops::Range<usize>) -> Bytes,
) -> Result<(Msg, usize), WireError> {
    if buf.len() < 4 {
        return Err(WireError::Incomplete {
            needed: 4 - buf.len(),
        });
    }
    let len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if len > MAX_FRAME_LEN {
        return Err(WireError::Oversize(len as usize));
    }
    let total = 4 + len as usize;
    if buf.len() < total {
        return Err(WireError::Incomplete {
            needed: total - buf.len(),
        });
    }
    if len == 0 {
        return Err(WireError::BadLength(0));
    }
    let ty = buf[4];
    let mut r = R {
        buf: &buf[..total],
        pos: 5,
        ty,
    };
    let msg = r.body(&mut mpdu)?;
    if r.pos != total {
        return Err(WireError::BadLength(ty));
    }
    Ok((msg, total))
}

struct R<'a> {
    buf: &'a [u8],
    pos: usize,
    ty: u8,
}

fn bad(field: &'static str, value: impl Into<i32>) -> WireError {
    WireError::BadValue {
        field,
        value: value.into(),
    }
}

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        let end = self.pos + n;
        if end > self.buf.len() {
            return Err(WireError::BadLength(self.ty));
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn arr<const N: usize>(&mut self) -> Result<[u8; N], WireError> {
        let mut a = [0; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }
    fn i8(&mut self) -> Result<i8, WireError> {
        Ok(self.u8()? as i8)
    }
    fn b(&mut self, field: &'static str) -> Result<bool, WireError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(bad(field, v)),
        }
    }
    fn u16(&mut self) -> Result<u16, WireError> {
        Ok(u16::from_le_bytes(self.arr()?))
    }
    fn i16(&mut self) -> Result<i16, WireError> {
        Ok(i16::from_le_bytes(self.arr()?))
    }
    fn u32(&mut self) -> Result<u32, WireError> {
        Ok(u32::from_le_bytes(self.arr()?))
    }
    fn u64(&mut self) -> Result<u64, WireError> {
        Ok(u64::from_le_bytes(self.arr()?))
    }
    fn str(&mut self) -> Result<String, WireError> {
        let n = self.u8()? as usize;
        let s = self.take(n)?;
        std::str::from_utf8(s)
            .map(str::to_owned)
            .map_err(|_| WireError::BadUtf8)
    }
    fn rest(&mut self) -> std::ops::Range<usize> {
        let r = self.pos..self.buf.len();
        self.pos = self.buf.len();
        r
    }
    fn rate_kind(&mut self) -> Result<RateKind, WireError> {
        match self.u8()? {
            0 => Ok(RateKind::Legacy),
            1 => Ok(RateKind::Ht),
            2 => Ok(RateKind::Vht),
            v => Err(bad("rate_kind", v)),
        }
    }

    fn body(
        &mut self,
        mpdu: &mut impl FnMut(std::ops::Range<usize>) -> Bytes,
    ) -> Result<Msg, WireError> {
        Ok(match self.ty {
            t::HELLO => Msg::Hello {
                proto: self.u16()?,
                client: self.str()?,
            },
            t::HELLO_ACK => Msg::HelloAck {
                proto: self.u16()?,
                daemon_version: self.str()?,
            },
            t::LIST_ADAPTERS => Msg::ListAdapters,
            t::ADAPTER_LIST => {
                let n = self.u8()? as usize;
                let mut list = Vec::with_capacity(n);
                for _ in 0..n {
                    list.push(AdapterInfo {
                        id: self.u32()?,
                        vid: self.u16()?,
                        pid: self.u16()?,
                        bus_path: self.str()?,
                        serial: self.str()?,
                        rfe: self.u8()?,
                        state: match self.u8()? {
                            0 => AdapterState::Free,
                            1 => AdapterState::Open,
                            2 => AdapterState::Error,
                            v => return Err(bad("state", v)),
                        },
                    });
                }
                Msg::AdapterList(list)
            }
            t::OPEN_ADAPTER => Msg::OpenAdapter {
                id: self.u32()?,
                fw: match self.u8()? {
                    0 => FwKind::Normal,
                    1 => FwKind::TenMhz,
                    v => return Err(bad("fw", v)),
                },
                rx: self.b("rx")?,
                tx: self.b("tx")?,
            },
            t::OPEN_ACK => Msg::OpenAck {
                id: self.u32()?,
                caps: Caps {
                    tx_5g: self.b("tx_5g")?,
                    tx_2g: self.b("tx_2g")?,
                    rx_2g: self.b("rx_2g")?,
                    widths: self.u8()?,
                    ldpc: self.b("ldpc")?,
                    stbc: self.b("stbc")?,
                    max_nss: self.u8()?,
                    tx_qdbm_min: self.i16()?,
                    tx_qdbm_max: self.i16()?,
                    hop_us_typ: self.u32()?,
                },
            },
            t::CLOSE_ADAPTER => Msg::CloseAdapter { id: self.u32()? },
            t::SET_CHANNEL => Msg::SetChannel {
                id: self.u32()?,
                number: self.u8()?,
                width_mhz: self.u8()?,
                sec: match self.i8()? {
                    -1 => SecOffset::Below,
                    0 => SecOffset::None,
                    1 => SecOffset::Above,
                    v => return Err(bad("sec", v)),
                },
                fast: self.b("fast")?,
            },
            t::SET_TX_POWER => Msg::SetTxPower {
                id: self.u32()?,
                qdbm: self.i16()?,
            },
            t::TX_POWER_ACK => Msg::TxPowerAck {
                id: self.u32()?,
                applied_qdbm: self.i16()?,
                readback_qdbm: self.i16()?,
            },
            t::SET_REGULATORY => Msg::SetRegulatory {
                id: self.u32()?,
                mode: match self.u8()? {
                    0 => RegMode::Unrestricted,
                    1 => RegMode::Pinned,
                    v => return Err(bad("mode", v)),
                },
                country: self.arr()?,
            },
            t::SET_CCA => Msg::SetCca {
                id: self.u32()?,
                mode: match self.u8()? {
                    0 => CcaMode::Normal,
                    1 => CcaMode::Disabled,
                    v => return Err(bad("mode", v)),
                },
            },
            t::SURVEY => Msg::Survey {
                id: self.u32()?,
                number: self.u8()?,
                width_mhz: self.u8()?,
                dwell_ms: self.u16()?,
            },
            t::SURVEY_RESULT => Msg::SurveyResult(SurveyMsg {
                id: self.u32()?,
                number: self.u8()?,
                dwell_ms: self.u16()?,
                cca: self.u32()?,
                false_alarm: self.u32()?,
                rx_frames: self.u32()?,
            }),
            t::OK => Msg::Ok {
                request_type: self.u8()?,
            },
            t::TX => Msg::Tx(TxMsg {
                id: self.u32()?,
                flags: self.u16()?,
                rate_kind: self.rate_kind()?,
                rate: self.u8()?,
                nss: self.u8()?,
                width_mhz: self.u8()?,
                power_offset_qdb: self.i8()?,
                channel: self.u8()?,
                mpdu: mpdu(self.rest()),
            }),
            t::SUBSCRIBE_RX => Msg::SubscribeRx {
                id: self.u32()?,
                mask: self.arr()?,
                value: self.arr()?,
            },
            t::RX => {
                let id = self.u32()?;
                let tsf_us = self.u64()?;
                let channel = self.u8()?;
                let width_mhz = self.u8()?;
                let rate_kind = self.rate_kind()?;
                let rate = self.u8()?;
                let nss = self.u8()?;
                let flags = self.u8()?;
                let n = self.u8()? as usize;
                let rssi_dbm = self.take(n)?.iter().map(|&v| v as i8).collect();
                let snr_db = self.take(n)?.iter().map(|&v| v as i8).collect();
                Msg::Rx(RxMsg {
                    id,
                    tsf_us,
                    channel,
                    width_mhz,
                    rate_kind,
                    rate,
                    nss,
                    flags,
                    rssi_dbm,
                    snr_db,
                    mpdu: mpdu(self.rest()),
                })
            }
            t::GET_STATS => Msg::GetStats { id: self.u32()? },
            t::STATS => Msg::Stats(StatsMsg {
                id: self.u32()?,
                rx_frames: self.u64()?,
                rx_crc_err: self.u64()?,
                tx_frames: self.u64()?,
                tx_err: self.u64()?,
                usb_in_err: self.u64()?,
                usb_out_err: self.u64()?,
                retunes: self.u32()?,
                retune_us_last: self.u32()?,
                thermal_raw: self.u8()?,
            }),
            t::GET_TSF => Msg::GetTsf { id: self.u32()? },
            t::TSF => Msg::Tsf {
                id: self.u32()?,
                tsf_us: self.u64()?,
            },
            t::EVENT => Msg::Event {
                id: self.u32()?,
                kind: match self.u8()? {
                    0 => EventKind::Unplugged,
                    1 => EventKind::Plugged,
                    2 => EventKind::FwFault,
                    3 => EventKind::ThermalRelock,
                    4 => EventKind::UsbStall,
                    v => return Err(bad("kind", v)),
                },
                detail: self.u32()?,
            },
            t::ERROR => Msg::Error {
                request_type: self.u8()?,
                code: match self.u16()? {
                    1 => ErrorCode::NoSuchAdapter,
                    2 => ErrorCode::Busy,
                    3 => ErrorCode::Unsupported,
                    4 => ErrorCode::UsbIo,
                    5 => ErrorCode::HalFault,
                    6 => ErrorCode::BadRequest,
                    7 => ErrorCode::RegulatoryRefused,
                    v => return Err(bad("code", v)),
                },
                message: self.str()?,
            },
            other => return Err(WireError::UnknownType(other)),
        })
    }
}
