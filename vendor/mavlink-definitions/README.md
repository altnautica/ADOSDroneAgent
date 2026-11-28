# MAVLink message definitions

The MAVLink XML message definitions from the upstream
[mavlink/mavlink](https://github.com/mavlink/mavlink) project, at commit
`20ed9b2760cffec2ac9becb9b8287cb2456d7ee7`: the `ardupilotmega.xml` dialect and
every file it includes (`common`, `standard`, `minimal`, `uAvionix`, `icarous`,
`loweheiser`, `cubepilot`, `csAirLink`), plus the upstream `COPYING`.

The files are unchanged except that the contact comment lines at the top of
some dialect files are removed. Message, enum and field content is byte-for-byte
upstream.

The upstream `COPYING` covers these files: the generator is (L)GPL v3, and the
message definitions and generated output are MIT under the exception it states.

## Use

`ados-capabilities-codegen` (`crates/ados-capabilities-codegen`) reads the
dialect and emits the CRC_EXTRA seed and payload lengths of every message named
in `crates/ados-protocol/mavlink-wire.toml` for the Rust, Python and Mission
Control framers. It also keeps the Android app's copy of these files
(`ADOSAndroidGCS/core/mavlink/definitions/`) byte-identical to this directory.

To move to a newer upstream revision, replace the files here, update the commit
above, and run `cargo run -p ados-capabilities-codegen` from `crates/`.
