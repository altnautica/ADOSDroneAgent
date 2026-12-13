//! One hand-computed byte vector per message type, plus round-trip and
//! malformed-input checks.

use ados_radio_wire::*;
use bytes::Bytes;
use proptest::prelude::*;

/// Asserts `msg` encodes to exactly `payload` behind its frame header and
/// that both decoders read it back.
fn golden(msg: Msg, ty: u8, payload: &[u8]) {
    let mut want = ((payload.len() + 1) as u32).to_le_bytes().to_vec();
    want.push(ty);
    want.extend_from_slice(payload);
    let mut got = Vec::new();
    encode(&msg, &mut got);
    assert_eq!(got, want, "{msg:?}");
    assert_eq!(decode(&want).unwrap(), (msg.clone(), want.len()));
    assert_eq!(decode_bytes(&Bytes::from(want.clone())).unwrap().0, msg);
}

#[test]
fn hello() {
    golden(
        Msg::Hello {
            proto: 1,
            client: "ab".into(),
        },
        0x01,
        &[0x01, 0x00, 0x02, b'a', b'b'],
    );
}

#[test]
fn hello_ack() {
    golden(
        Msg::HelloAck {
            proto: 0x0102,
            daemon_version: "v".into(),
        },
        0x02,
        &[0x02, 0x01, 0x01, b'v'],
    );
}

#[test]
fn list_adapters() {
    golden(Msg::ListAdapters, 0x10, &[]);
}

#[test]
fn adapter_list() {
    golden(
        Msg::AdapterList(vec![AdapterInfo {
            id: 7,
            vid: 0x0bda,
            pid: 0xa81a,
            bus_path: "1-2".into(),
            serial: String::new(),
            rfe: 21,
            state: AdapterState::Open,
        }]),
        0x11,
        &[
            1, 7, 0, 0, 0, 0xda, 0x0b, 0x1a, 0xa8, 3, b'1', b'-', b'2', 0, 21, 1,
        ],
    );
}

#[test]
fn open_adapter() {
    golden(
        Msg::OpenAdapter {
            id: 0x01020304,
            fw: FwKind::TenMhz,
            rx: true,
            tx: false,
        },
        0x12,
        &[4, 3, 2, 1, 1, 1, 0],
    );
}

#[test]
fn open_ack() {
    golden(
        Msg::OpenAck {
            id: 2,
            caps: Caps {
                tx_5g: true,
                tx_2g: false,
                rx_2g: true,
                widths: 0b0_1111,
                ldpc: true,
                stbc: true,
                max_nss: 2,
                tx_qdbm_min: -8,
                tx_qdbm_max: 100,
                hop_us_typ: 2500,
            },
        },
        0x13,
        &[
            2, 0, 0, 0, 1, 0, 1, 0x0f, 1, 1, 2, 0xf8, 0xff, 100, 0, 0xc4, 0x09, 0, 0,
        ],
    );
}

#[test]
fn close_adapter() {
    golden(Msg::CloseAdapter { id: 9 }, 0x14, &[9, 0, 0, 0]);
}

#[test]
fn set_channel() {
    golden(
        Msg::SetChannel {
            id: 1,
            number: 149,
            width_mhz: 40,
            sec: SecOffset::Below,
            fast: true,
        },
        0x20,
        &[1, 0, 0, 0, 149, 40, 0xff, 1],
    );
}

#[test]
fn set_tx_power() {
    golden(
        Msg::SetTxPower { id: 1, qdbm: -4 },
        0x21,
        &[1, 0, 0, 0, 0xfc, 0xff],
    );
}

#[test]
fn tx_power_ack() {
    golden(
        Msg::TxPowerAck {
            id: 1,
            applied_qdbm: 60,
            readback_qdbm: 0x0102,
        },
        0x22,
        &[1, 0, 0, 0, 60, 0, 2, 1],
    );
}

#[test]
fn set_regulatory() {
    golden(
        Msg::SetRegulatory {
            id: 1,
            mode: RegMode::Pinned,
            country: *b"US",
        },
        0x23,
        &[1, 0, 0, 0, 1, b'U', b'S'],
    );
}

#[test]
fn set_cca() {
    golden(
        Msg::SetCca {
            id: 1,
            mode: CcaMode::Disabled,
        },
        0x24,
        &[1, 0, 0, 0, 1],
    );
}

#[test]
fn ok() {
    golden(Msg::Ok { request_type: 0x20 }, 0x2f, &[0x20]);
}

#[test]
fn tx() {
    golden(
        Msg::Tx(TxMsg {
            id: 1,
            flags: TX_FLAG_LDPC | TX_FLAG_STBC,
            rate_kind: RateKind::Vht,
            rate: 8,
            nss: 1,
            width_mhz: 40,
            power_offset_qdb: -2,
            channel: 0,
            mpdu: Bytes::from_static(&[0x08, 0x01, 0xaa]),
        }),
        0x30,
        &[
            1, 0, 0, 0, 0x06, 0x00, 2, 8, 1, 40, 0xfe, 0, 0x08, 0x01, 0xaa,
        ],
    );
}

#[test]
fn subscribe_rx() {
    let mut mask = [0u8; 24];
    let mut value = [0u8; 24];
    mask[0] = 0xff;
    value[0] = 0x08;
    let mut payload = vec![3, 0, 0, 0];
    payload.extend_from_slice(&mask);
    payload.extend_from_slice(&value);
    golden(Msg::SubscribeRx { id: 3, mask, value }, 0x41, &payload);
}

#[test]
fn rx() {
    golden(
        Msg::Rx(RxMsg {
            id: 1,
            tsf_us: 0x0102030405060708,
            channel: 149,
            width_mhz: 20,
            rate_kind: RateKind::Ht,
            rate: 1,
            nss: 1,
            flags: RX_FLAG_CRC_OK | RX_FLAG_SGI,
            rssi_dbm: vec![-52, -55],
            snr_db: vec![30, 28],
            mpdu: Bytes::from_static(&[0x08, 0x00]),
        }),
        0x40,
        &[
            1, 0, 0, 0, 8, 7, 6, 5, 4, 3, 2, 1, 149, 20, 1, 1, 1, 0x09, 2, 0xcc, 0xc9, 30, 28,
            0x08, 0x00,
        ],
    );
}

#[test]
fn get_stats() {
    golden(Msg::GetStats { id: 5 }, 0x50, &[5, 0, 0, 0]);
}

#[test]
fn stats() {
    let s = StatsMsg {
        id: 1,
        rx_frames: 2,
        rx_crc_err: 3,
        tx_frames: 4,
        tx_err: 5,
        usb_in_err: 6,
        usb_out_err: 7,
        retunes: 8,
        retune_us_last: 9,
        thermal_raw: 10,
    };
    let mut p = vec![1, 0, 0, 0];
    for v in 2u64..=7 {
        p.extend_from_slice(&v.to_le_bytes());
    }
    p.extend_from_slice(&[8, 0, 0, 0, 9, 0, 0, 0, 10]);
    assert_eq!(p.len(), 61);
    golden(Msg::Stats(s), 0x51, &p);
}

#[test]
fn get_tsf() {
    golden(Msg::GetTsf { id: 1 }, 0x60, &[1, 0, 0, 0]);
}

#[test]
fn tsf() {
    golden(
        Msg::Tsf {
            id: 1,
            tsf_us: 0x1_0000_00ff,
        },
        0x61,
        &[1, 0, 0, 0, 0xff, 0, 0, 0, 1, 0, 0, 0],
    );
}

#[test]
fn event() {
    golden(
        Msg::Event {
            id: 1,
            kind: EventKind::UsbStall,
            detail: 0x0a0b,
        },
        0x70,
        &[1, 0, 0, 0, 4, 0x0b, 0x0a, 0, 0],
    );
}

#[test]
fn error() {
    golden(
        Msg::Error {
            request_type: 0x30,
            code: ErrorCode::Unsupported,
            message: "2g".into(),
        },
        0x7f,
        &[0x30, 3, 0, 2, b'2', b'g'],
    );
}

#[test]
fn error_code_values() {
    assert_eq!(ErrorCode::NoSuchAdapter as u16, 1);
    assert_eq!(ErrorCode::RegulatoryRefused as u16, 7);
}

fn sample() -> Vec<u8> {
    let mut b = Vec::new();
    encode(
        &Msg::Error {
            request_type: 1,
            code: ErrorCode::Busy,
            message: "busy".into(),
        },
        &mut b,
    );
    b
}

#[test]
fn truncated_input_is_incomplete() {
    let full = sample();
    for cut in 0..full.len() {
        match decode(&full[..cut]) {
            Err(WireError::Incomplete { needed }) => {
                let n = if cut < 4 { 4 - cut } else { full.len() - cut };
                assert_eq!(needed, n, "cut {cut}");
            }
            other => panic!("cut {cut}: {other:?}"),
        }
    }
}

#[test]
fn decodes_first_frame_of_a_stream() {
    let mut buf = sample();
    let first = buf.len();
    encode(&Msg::ListAdapters, &mut buf);
    let (_, used) = decode(&buf).unwrap();
    assert_eq!(used, first);
    assert_eq!(decode(&buf[used..]).unwrap().0, Msg::ListAdapters);
}

#[test]
fn oversize_rejected_from_header() {
    let len = (MAX_FRAME_LEN + 1).to_le_bytes();
    assert_eq!(
        decode(&len),
        Err(WireError::Oversize(MAX_FRAME_LEN as usize + 1))
    );
    let big = Msg::Tx(TxMsg {
        id: 0,
        flags: 0,
        rate_kind: RateKind::Ht,
        rate: 0,
        nss: 1,
        width_mhz: 20,
        power_offset_qdb: 0,
        channel: 0,
        mpdu: Bytes::from(vec![0; MAX_FRAME_LEN as usize]),
    });
    let mut out = vec![0xee];
    assert!(matches!(
        try_encode(&big, &mut out),
        Err(WireError::Oversize(_))
    ));
    assert_eq!(out, [0xee]);
}

#[test]
fn malformed_frames() {
    assert_eq!(
        decode(&[1, 0, 0, 0, 0x99]),
        Err(WireError::UnknownType(0x99))
    );
    assert_eq!(
        decode(&[4, 0, 0, 0, 0x01, 1, 0, 0xff]),
        Err(WireError::BadLength(0x01))
    );
    assert_eq!(
        decode(&[5, 0, 0, 0, 0x01, 1, 0, 1, 0xff]),
        Err(WireError::BadUtf8)
    );
    assert_eq!(
        decode(&[3, 0, 0, 0, 0x2f, 1, 2]),
        Err(WireError::BadLength(0x2f))
    );
    assert_eq!(
        decode(&[6, 0, 0, 0, 0x24, 1, 0, 0, 0, 2]),
        Err(WireError::BadValue {
            field: "mode",
            value: 2
        })
    );
    assert_eq!(
        decode(&[9, 0, 0, 0, 0x20, 1, 0, 0, 0, 36, 20, 2, 0]),
        Err(WireError::BadValue {
            field: "sec",
            value: 2
        })
    );
}

#[test]
fn lenient_encode_truncates_long_strings_on_char_boundary() {
    let long = "é".repeat(200);
    let msg = Msg::Hello {
        proto: 1,
        client: long.clone(),
    };
    let mut out = Vec::new();
    assert_eq!(try_encode(&msg, &mut out), Err(WireError::StringTooLong));
    encode(&msg, &mut out);
    match decode(&out).unwrap().0 {
        Msg::Hello { client, .. } => assert_eq!(client, "é".repeat(127)),
        m => panic!("{m:?}"),
    }
}

#[test]
fn decode_bytes_shares_storage() {
    let mut buf = Vec::new();
    encode(
        &Msg::Tx(TxMsg {
            id: 0,
            flags: 0,
            rate_kind: RateKind::Legacy,
            rate: 12,
            nss: 1,
            width_mhz: 20,
            power_offset_qdb: 0,
            channel: 0,
            mpdu: Bytes::from_static(b"frame"),
        }),
        &mut buf,
    );
    let b = Bytes::from(buf);
    match decode_bytes(&b).unwrap().0 {
        Msg::Tx(t) => {
            assert_eq!(&t.mpdu[..], b"frame");
            assert_eq!(t.mpdu.as_ptr(), b[b.len() - 5..].as_ptr());
        }
        m => panic!("{m:?}"),
    }
}

fn s() -> impl Strategy<Value = String> {
    proptest::string::string_regex("[a-z0-9é-]{0,40}").unwrap()
}

fn rate_kind() -> impl Strategy<Value = RateKind> {
    prop_oneof![
        Just(RateKind::Legacy),
        Just(RateKind::Ht),
        Just(RateKind::Vht)
    ]
}

fn bytes() -> impl Strategy<Value = Bytes> {
    proptest::collection::vec(any::<u8>(), 0..300).prop_map(Bytes::from)
}

fn adapter() -> impl Strategy<Value = AdapterInfo> {
    (
        any::<u32>(),
        any::<u16>(),
        any::<u16>(),
        s(),
        s(),
        any::<u8>(),
        0u8..3,
    )
        .prop_map(|(id, vid, pid, bus_path, serial, rfe, st)| AdapterInfo {
            id,
            vid,
            pid,
            bus_path,
            serial,
            rfe,
            state: [AdapterState::Free, AdapterState::Open, AdapterState::Error][st as usize],
        })
}

fn caps() -> impl Strategy<Value = Caps> {
    (
        any::<[bool; 5]>(),
        any::<u8>(),
        any::<u8>(),
        any::<i16>(),
        any::<i16>(),
        any::<u32>(),
    )
        .prop_map(|(b, widths, max_nss, lo, hi, hop)| Caps {
            tx_5g: b[0],
            tx_2g: b[1],
            rx_2g: b[2],
            widths,
            ldpc: b[3],
            stbc: b[4],
            max_nss,
            tx_qdbm_min: lo,
            tx_qdbm_max: hi,
            hop_us_typ: hop,
        })
}

fn msg() -> impl Strategy<Value = Msg> {
    let tx = (
        any::<u32>(),
        any::<u16>(),
        rate_kind(),
        any::<[u8; 4]>(),
        any::<i8>(),
        bytes(),
    )
        .prop_map(|(id, flags, rate_kind, a, power_offset_qdb, mpdu)| {
            Msg::Tx(TxMsg {
                id,
                flags,
                rate_kind,
                rate: a[0],
                nss: a[1],
                width_mhz: a[2],
                power_offset_qdb,
                channel: a[3],
                mpdu,
            })
        });
    let rx = (
        any::<u32>(),
        any::<u64>(),
        rate_kind(),
        any::<[u8; 5]>(),
        proptest::collection::vec(any::<(i8, i8)>(), 0..4),
        bytes(),
    )
        .prop_map(|(id, tsf_us, rate_kind, a, chains, mpdu)| {
            Msg::Rx(RxMsg {
                id,
                tsf_us,
                channel: a[0],
                width_mhz: a[1],
                rate_kind,
                rate: a[2],
                nss: a[3],
                flags: a[4],
                rssi_dbm: chains.iter().map(|c| c.0).collect(),
                snr_db: chains.iter().map(|c| c.1).collect(),
                mpdu,
            })
        });
    let stats = (
        any::<u32>(),
        any::<[u64; 6]>(),
        any::<[u32; 2]>(),
        any::<u8>(),
    )
        .prop_map(|(id, c, r, thermal_raw)| {
            Msg::Stats(StatsMsg {
                id,
                rx_frames: c[0],
                rx_crc_err: c[1],
                tx_frames: c[2],
                tx_err: c[3],
                usb_in_err: c[4],
                usb_out_err: c[5],
                retunes: r[0],
                retune_us_last: r[1],
                thermal_raw,
            })
        });
    let sec = prop_oneof![
        Just(SecOffset::Below),
        Just(SecOffset::None),
        Just(SecOffset::Above)
    ];
    let code = (1u16..=7).prop_map(|c| {
        use ErrorCode::*;
        [
            NoSuchAdapter,
            Busy,
            Unsupported,
            UsbIo,
            HalFault,
            BadRequest,
            RegulatoryRefused,
        ][c as usize - 1]
    });
    let kind = (0u8..5).prop_map(|k| {
        use EventKind::*;
        [Unplugged, Plugged, FwFault, ThermalRelock, UsbStall][k as usize]
    });
    prop_oneof![
        (any::<u16>(), s()).prop_map(|(proto, client)| Msg::Hello { proto, client }),
        (any::<u16>(), s()).prop_map(|(proto, daemon_version)| Msg::HelloAck {
            proto,
            daemon_version
        }),
        Just(Msg::ListAdapters),
        proptest::collection::vec(adapter(), 0..4).prop_map(Msg::AdapterList),
        (any::<u32>(), any::<bool>(), any::<bool>(), any::<bool>()).prop_map(|(id, f, rx, tx)| {
            Msg::OpenAdapter {
                id,
                fw: if f { FwKind::TenMhz } else { FwKind::Normal },
                rx,
                tx,
            }
        }),
        (any::<u32>(), caps()).prop_map(|(id, caps)| Msg::OpenAck { id, caps }),
        any::<u32>().prop_map(|id| Msg::CloseAdapter { id }),
        (any::<u32>(), any::<u8>(), any::<u8>(), sec, any::<bool>()).prop_map(
            |(id, number, width_mhz, sec, fast)| Msg::SetChannel {
                id,
                number,
                width_mhz,
                sec,
                fast
            }
        ),
        (any::<u32>(), any::<i16>()).prop_map(|(id, qdbm)| Msg::SetTxPower { id, qdbm }),
        (any::<u32>(), any::<i16>(), any::<i16>()).prop_map(|(id, a, r)| Msg::TxPowerAck {
            id,
            applied_qdbm: a,
            readback_qdbm: r
        }),
        (any::<u32>(), any::<bool>(), any::<[u8; 2]>()).prop_map(|(id, p, country)| {
            Msg::SetRegulatory {
                id,
                mode: if p {
                    RegMode::Pinned
                } else {
                    RegMode::Unrestricted
                },
                country,
            }
        }),
        (any::<u32>(), any::<bool>()).prop_map(|(id, d)| Msg::SetCca {
            id,
            mode: if d {
                CcaMode::Disabled
            } else {
                CcaMode::Normal
            }
        }),
        (any::<u32>(), any::<u8>(), any::<u8>(), any::<u16>()).prop_map(
            |(id, number, width_mhz, dwell_ms)| Msg::Survey {
                id,
                number,
                width_mhz,
                dwell_ms
            }
        ),
        (any::<u32>(), any::<u8>(), any::<u16>(), any::<[u32; 3]>()).prop_map(
            |(id, number, dwell_ms, [cca, false_alarm, rx_frames])| Msg::SurveyResult(SurveyMsg {
                id,
                number,
                dwell_ms,
                cca,
                false_alarm,
                rx_frames
            })
        ),
        any::<u8>().prop_map(|request_type| Msg::Ok { request_type }),
        tx,
        (any::<u32>(), any::<[u8; 24]>(), any::<[u8; 24]>())
            .prop_map(|(id, mask, value)| Msg::SubscribeRx { id, mask, value }),
        rx,
        any::<u32>().prop_map(|id| Msg::GetStats { id }),
        stats,
        any::<u32>().prop_map(|id| Msg::GetTsf { id }),
        (any::<u32>(), any::<u64>()).prop_map(|(id, tsf_us)| Msg::Tsf { id, tsf_us }),
        (any::<u32>(), kind, any::<u32>()).prop_map(|(id, kind, detail)| Msg::Event {
            id,
            kind,
            detail
        }),
        (any::<u8>(), code, s()).prop_map(|(request_type, code, message)| Msg::Error {
            request_type,
            code,
            message
        }),
    ]
}

proptest! {
    #[test]
    fn round_trip(m in msg()) {
        let mut buf = Vec::new();
        try_encode(&m, &mut buf).unwrap();
        prop_assert_eq!(decode(&buf).unwrap(), (m.clone(), buf.len()));
        prop_assert_eq!(decode_bytes(&Bytes::from(buf)).unwrap().0, m);
    }

    #[test]
    fn arbitrary_input_never_panics(data in proptest::collection::vec(any::<u8>(), 0..64)) {
        let _ = decode(&data);
    }

    /// A valid frame with bytes flipped, then cut short: either decoded
    /// within the bytes given or refused, by both decoders alike.
    #[test]
    fn damaged_frames_are_decoded_in_bounds_or_refused(
        m in msg(),
        flips in proptest::collection::vec((any::<proptest::sample::Index>(), 1u8..), 0..4),
        cut in any::<proptest::sample::Index>(),
    ) {
        let mut buf = Vec::new();
        try_encode(&m, &mut buf).unwrap();
        for (at, v) in flips {
            let i = at.index(buf.len());
            buf[i] ^= v;
        }
        buf.truncate(cut.index(buf.len() + 1));
        let slice = decode(&buf);
        if let Ok((_, used)) = &slice {
            prop_assert!(*used <= buf.len());
        }
        let owned = decode_bytes(&Bytes::from(buf));
        prop_assert_eq!(slice.is_ok(), owned.is_ok());
    }
}

#[test]
fn survey() {
    golden(
        Msg::Survey {
            id: 2,
            number: 157,
            width_mhz: 20,
            dwell_ms: 0x0190,
        },
        0x26,
        &[2, 0, 0, 0, 157, 20, 0x90, 0x01],
    );
}

#[test]
fn survey_result() {
    golden(
        Msg::SurveyResult(SurveyMsg {
            id: 2,
            number: 157,
            dwell_ms: 400,
            cca: 0x0102_0304,
            false_alarm: 7,
            rx_frames: 9,
        }),
        0x27,
        &[
            2, 0, 0, 0, 157, 0x90, 0x01, 4, 3, 2, 1, 7, 0, 0, 0, 9, 0, 0, 0,
        ],
    );
}
