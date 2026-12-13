//! Frame encoder and decode entry points.

use bytes::Bytes;

use crate::decode::decode_with;
use crate::msg_type as t;
use crate::*;

/// Append `msg` to `out` as one frame.
///
/// Strings longer than 255 bytes are cut at the last character boundary that
/// fits, and lists longer than 255 entries (adapters, receive chains) are cut
/// to 255. A frame larger than [`MAX_FRAME_LEN`] is written anyway and
/// rejected by the peer's decoder; use [`try_encode`] to refuse such input
/// instead.
pub fn encode(msg: &Msg, out: &mut Vec<u8>) {
    // Lenient mode never returns an error.
    let _ = write_frame(msg, out, false);
}

/// Append `msg` to `out` as one frame, failing instead of truncating.
///
/// On error `out` is left unchanged.
pub fn try_encode(msg: &Msg, out: &mut Vec<u8>) -> Result<(), WireError> {
    let start = out.len();
    let r = write_frame(msg, out, true);
    if r.is_err() {
        out.truncate(start);
    }
    r
}

/// Decode one frame from the front of `buf`, copying any MPDU.
///
/// Returns the message and the number of bytes consumed.
pub fn decode(buf: &[u8]) -> Result<(Msg, usize), WireError> {
    decode_with(buf, |r| Bytes::copy_from_slice(&buf[r]))
}

/// Decode one frame from the front of `buf`; an MPDU shares `buf`'s storage.
pub fn decode_bytes(buf: &Bytes) -> Result<(Msg, usize), WireError> {
    decode_with(buf, |r| buf.slice(r))
}

fn write_frame(msg: &Msg, out: &mut Vec<u8>, strict: bool) -> Result<(), WireError> {
    let start = out.len();
    out.extend_from_slice(&[0; 4]);
    out.push(msg.type_byte());
    let mut w = W { out, strict };
    w.body(msg)?;
    let len = out.len() - start - 4;
    if strict && len > MAX_FRAME_LEN as usize {
        return Err(WireError::Oversize(len));
    }
    out[start..start + 4].copy_from_slice(&(len as u32).to_le_bytes());
    Ok(())
}

struct W<'a> {
    out: &'a mut Vec<u8>,
    strict: bool,
}

impl W<'_> {
    fn u8(&mut self, v: u8) {
        self.out.push(v);
    }
    fn b(&mut self, v: bool) {
        self.out.push(v as u8);
    }
    fn u16(&mut self, v: u16) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn i16(&mut self, v: i16) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn count(&mut self, n: usize) -> Result<usize, WireError> {
        if n > 255 {
            if self.strict {
                return Err(WireError::TooMany);
            }
            return Ok(255);
        }
        Ok(n)
    }
    fn str(&mut self, s: &str) -> Result<(), WireError> {
        let mut end = s.len();
        if end > 255 {
            if self.strict {
                return Err(WireError::StringTooLong);
            }
            end = 255;
            while !s.is_char_boundary(end) {
                end -= 1;
            }
        }
        self.out.push(end as u8);
        self.out.extend_from_slice(&s.as_bytes()[..end]);
        Ok(())
    }

    fn body(&mut self, msg: &Msg) -> Result<(), WireError> {
        match msg {
            Msg::Hello { proto, client } => {
                self.u16(*proto);
                self.str(client)?;
            }
            Msg::HelloAck {
                proto,
                daemon_version,
            } => {
                self.u16(*proto);
                self.str(daemon_version)?;
            }
            Msg::ListAdapters => {}
            Msg::AdapterList(list) => {
                let n = self.count(list.len())?;
                self.u8(n as u8);
                for a in &list[..n] {
                    self.u32(a.id);
                    self.u16(a.vid);
                    self.u16(a.pid);
                    self.str(&a.bus_path)?;
                    self.str(&a.serial)?;
                    self.u8(a.rfe);
                    self.u8(a.state as u8);
                }
            }
            Msg::OpenAdapter { id, fw, rx, tx } => {
                self.u32(*id);
                self.u8(*fw as u8);
                self.b(*rx);
                self.b(*tx);
            }
            Msg::OpenAck { id, caps: c } => {
                self.u32(*id);
                self.b(c.tx_5g);
                self.b(c.tx_2g);
                self.b(c.rx_2g);
                self.u8(c.widths);
                self.b(c.ldpc);
                self.b(c.stbc);
                self.u8(c.max_nss);
                self.i16(c.tx_qdbm_min);
                self.i16(c.tx_qdbm_max);
                self.u32(c.hop_us_typ);
            }
            Msg::CloseAdapter { id } | Msg::GetStats { id } | Msg::GetTsf { id } => self.u32(*id),
            Msg::SetChannel {
                id,
                number,
                width_mhz,
                sec,
                fast,
            } => {
                self.u32(*id);
                self.u8(*number);
                self.u8(*width_mhz);
                self.u8(*sec as i8 as u8);
                self.b(*fast);
            }
            Msg::SetTxPower { id, qdbm } => {
                self.u32(*id);
                self.i16(*qdbm);
            }
            Msg::TxPowerAck {
                id,
                applied_qdbm,
                readback_qdbm,
            } => {
                self.u32(*id);
                self.i16(*applied_qdbm);
                self.i16(*readback_qdbm);
            }
            Msg::SetRegulatory { id, mode, country } => {
                self.u32(*id);
                self.u8(*mode as u8);
                self.out.extend_from_slice(country);
            }
            Msg::SetCca { id, mode } => {
                self.u32(*id);
                self.u8(*mode as u8);
            }
            Msg::Survey {
                id,
                number,
                width_mhz,
                dwell_ms,
            } => {
                self.u32(*id);
                self.u8(*number);
                self.u8(*width_mhz);
                self.u16(*dwell_ms);
            }
            Msg::SurveyResult(s) => {
                self.u32(s.id);
                self.u8(s.number);
                self.u16(s.dwell_ms);
                self.u32(s.cca);
                self.u32(s.false_alarm);
                self.u32(s.rx_frames);
            }
            Msg::Ok { request_type } => self.u8(*request_type),
            Msg::Tx(m) => {
                self.u32(m.id);
                self.u16(m.flags);
                self.u8(m.rate_kind as u8);
                self.u8(m.rate);
                self.u8(m.nss);
                self.u8(m.width_mhz);
                self.u8(m.power_offset_qdb as u8);
                self.u8(m.channel);
                self.out.extend_from_slice(&m.mpdu);
            }
            Msg::SubscribeRx { id, mask, value } => {
                self.u32(*id);
                self.out.extend_from_slice(mask);
                self.out.extend_from_slice(value);
            }
            Msg::Rx(m) => {
                if self.strict && m.rssi_dbm.len() != m.snr_db.len() {
                    return Err(WireError::BadLength(t::RX));
                }
                let n = self.count(m.rssi_dbm.len().min(m.snr_db.len()))?;
                self.u32(m.id);
                self.u64(m.tsf_us);
                self.u8(m.channel);
                self.u8(m.width_mhz);
                self.u8(m.rate_kind as u8);
                self.u8(m.rate);
                self.u8(m.nss);
                self.u8(m.flags);
                self.u8(n as u8);
                self.out.extend(m.rssi_dbm[..n].iter().map(|&v| v as u8));
                self.out.extend(m.snr_db[..n].iter().map(|&v| v as u8));
                self.out.extend_from_slice(&m.mpdu);
            }
            Msg::Stats(s) => {
                self.u32(s.id);
                self.u64(s.rx_frames);
                self.u64(s.rx_crc_err);
                self.u64(s.tx_frames);
                self.u64(s.tx_err);
                self.u64(s.usb_in_err);
                self.u64(s.usb_out_err);
                self.u32(s.retunes);
                self.u32(s.retune_us_last);
                self.u8(s.thermal_raw);
            }
            Msg::Tsf { id, tsf_us } => {
                self.u32(*id);
                self.u64(*tsf_us);
            }
            Msg::Event { id, kind, detail } => {
                self.u32(*id);
                self.u8(*kind as u8);
                self.u32(*detail);
            }
            Msg::Error {
                request_type,
                code,
                message,
            } => {
                self.u8(*request_type);
                self.u16(*code as u16);
                self.str(message)?;
            }
        }
        Ok(())
    }
}
