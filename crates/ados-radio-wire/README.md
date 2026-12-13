# ados-radio-wire

[![crates.io](https://img.shields.io/crates/v/ados-radio-wire.svg)](https://crates.io/crates/ados-radio-wire)
[![docs.rs](https://img.shields.io/docsrs/ados-radio-wire)](https://docs.rs/ados-radio-wire)
[![license](https://img.shields.io/crates/l/ados-radio-wire.svg)](#license)
[![MSRV](https://img.shields.io/badge/MSRV-1.93-blue.svg)](https://github.com/altnautica/ADOSDroneAgent/blob/main/crates/Cargo.toml)

**Message protocol between a userspace Wi-Fi radio driver process and its clients: adapters, channels, power, raw 802.11 frames with radio metadata.**

A radio driver that runs as its own process needs a small, stable protocol to talk to the programs that use it. This crate defines that protocol and its byte layout: listing and opening USB adapters, tuning, transmit power, regulatory and CCA settings, channel surveys, injecting raw 802.11 frames with per-frame rate and power, and receiving frames with chip timestamp and per-chain RSSI and SNR. It carries no link policy; framing, coding and encryption stay with the client.

Every frame is a little-endian `u32` length (the bytes after it), a `u8` message type, then the payload. Strings are a `u8` length followed by UTF-8. Frames longer than 64 KiB are rejected. Decoding a partial buffer returns `WireError::Incomplete`, so a stream reader can wait for more bytes; `decode_bytes` hands back MPDUs that share the input buffer without copying.

```rust
use ados_radio_wire::{decode, encode, Msg, PROTO_VERSION};

let mut buf = Vec::new();
encode(&Msg::Hello { proto: PROTO_VERSION, client: "gs".into() }, &mut buf);
assert_eq!(buf, [6, 0, 0, 0, 0x01, 2, 0, 2, b'g', b's']);

let (msg, used) = decode(&buf).unwrap();
assert_eq!(used, buf.len());
assert_eq!(msg, Msg::Hello { proto: PROTO_VERSION, client: "gs".into() });
```

## Part of ADOS

Used by the [ADOS Drone Agent](https://github.com/altnautica/ADOSDroneAgent), the onboard software of the ADOS software-defined drone platform.
[All ADOS crates](https://github.com/altnautica/ADOSDroneAgent/tree/main/crates#published-crates) · [Docs](https://docs.altnautica.com) · [Discord](https://discord.gg/uxbvuD4d5q)

### Other ADOS crates

<!-- ados-family:crates -->
<!-- /ados-family:crates -->

### ADOS repositories

<!-- ados-family:repos -->
<!-- /ados-family:repos -->

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
