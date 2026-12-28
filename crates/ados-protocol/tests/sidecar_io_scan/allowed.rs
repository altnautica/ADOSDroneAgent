//! The code allowed to read, rename or bind on its own, with what it touches.

/// `(file, function, what it reads)`: JSON that is no sidecar, except the one
/// sidecar reader itself.
pub const JSON_READERS: &[(&str, &str, &str)] = &[
    (
        "ados-config/src/capture_storage/root.rs",
        "read_sticky",
        "the chosen capture root",
    ),
    (
        "ados-control-core/src/dashboard_pin/helpers.rs",
        "read_doc",
        "the dashboard PIN record",
    ),
    ("ados-control-core/src/mcp.rs", "load", "the tool tokens"),
    (
        "ados-control-core/src/pairing_store.rs",
        "read",
        "the pairing record",
    ),
    (
        "ados-control-core/src/param_store.rs",
        "read_document",
        "the parameter cache",
    ),
    (
        "ados-control-core/src/state.rs",
        "version_from_install_result_at",
        "the install result",
    ),
    (
        "ados-control-gs/src/routes/ground_station_uplink/phones.rs",
        "load",
        "the approved phones",
    ),
    (
        "ados-control-gs/src/routes/ground_station_uplink/sign.rs",
        "load",
        "the spent request nonces",
    ),
    (
        "ados-control-gs/src/routes/gs_fleet_join/invite.rs",
        "load",
        "the live join invite",
    ),
    (
        "ados-control-gs/src/routes/gs_network.rs",
        "active_uplink_from",
        "the uplink-active flag, whose presence is the signal",
    ),
    (
        "ados-control-gs/src/routes/gs_status/network.rs",
        "uplink_view",
        "the uplink-active flag, whose presence is the signal",
    ),
    (
        "ados-control-gs/src/routes/gs_ws/uplink.rs",
        "read_uplink_flag",
        "the uplink-active flag, whose presence is the signal",
    ),
    (
        "ados-control-plugins/src/routes/plugins_lifecycle/jobs.rs",
        "read_snapshot",
        "an install job record, streamed with its own change stamp",
    ),
    (
        "ados-control/src/routes/fc_identity/restart.rs",
        "attempt",
        "the one restart made for a system id, kept across reboots",
    ),
    (
        "ados-control/src/routes/lcd/mod.rs",
        "has_fit",
        "the touch calibration",
    ),
    (
        "ados-control/src/routes/mac_pin.rs",
        "proposed_mac_for",
        "the MAC pin state",
    ),
    (
        "ados-control/src/routes/sensing/sensors.rs",
        "read_rig_doc",
        "the sensor rig document",
    ),
    (
        "ados-control/src/routes/setup/hardware/mod.rs",
        "read",
        "the last hardware check",
    ),
    (
        "ados-control/src/routes/setup/wizard.rs",
        "read",
        "the setup wizard state",
    ),
    (
        "ados-control/src/routes/vision_upload.rs",
        "upsert_catalog",
        "the uploaded model list",
    ),
    (
        "ados-display/src/state_source.rs",
        "load_api_key",
        "the pairing record",
    ),
    (
        "ados-groundlink/src/daemon/groups/channels.rs",
        "load",
        "the channels the radio groups' drones are on",
    ),
    ("ados-groundlink/src/fleet.rs", "load", "the fleet registry"),
    (
        "ados-groundlink/src/mesh/gateway.rs",
        "pinned_gateway",
        "the mesh gateway choice",
    ),
    (
        "ados-groundlink/src/pairing/rekey.rs",
        "load_paired_relays",
        "the paired relays",
    ),
    (
        "ados-groundlink/src/pairing/relay_rekey.rs",
        "load_state",
        "the relay join state",
    ),
    (
        "ados-groundlink/src/pairing/revocations.rs",
        "load_from",
        "the revoked relays",
    ),
    (
        "ados-hal-probe/src/lidar_port.rs",
        "configured_device",
        "a plugin's settings",
    ),
    (
        "ados-hal-probe/src/lidar_port.rs",
        "rig_declares_lidar",
        "the sensor rig document",
    ),
    (
        "ados-hmi/src/affine/persist.rs",
        "read_valid_blob",
        "the touch calibration",
    ),
    (
        "ados-installer/src/rollback/transaction.rs",
        "load",
        "the upgrade transaction",
    ),
    (
        "ados-link-model/src/selection.rs",
        "load",
        "the drone an operator chose, kept across restarts",
    ),
    ("ados-lora/src/ledger.rs", "open", "the airtime ledger"),
    (
        "ados-macpin/src/engine.rs",
        "load_state_from",
        "the MAC pin state",
    ),
    (
        "ados-macpin/src/engine/projection.rs",
        "read_state",
        "the MAC pin state",
    ),
    (
        "ados-mavlink-router/src/param_cache.rs",
        "load",
        "the parameter cache",
    ),
    (
        "ados-mavlink-router/src/param_cache.rs",
        "load_fc",
        "the recorded flight controller",
    ),
    (
        "ados-net/src/data_cap/tracker.rs",
        "load_state",
        "the modem usage counters",
    ),
    (
        "ados-pilot/src/setup/store.rs",
        "load",
        "the aircraft store",
    ),
    (
        "ados-plugin-host/src/attestation.rs",
        "read_from",
        "an installed plugin's attestation",
    ),
    (
        "ados-plugin-host/src/realhost/config_store.rs",
        "load",
        "a plugin's settings",
    ),
    (
        "ados-plugin-host/src/realhost/thrust_semantics.rs",
        "read_json",
        "the parameter cache",
    ),
    (
        "ados-plugin-host/src/state.rs",
        "load_state_checked",
        "the installed plugins",
    ),
    (
        "ados-protocol/src/fleet_join/membership.rs",
        "load",
        "the fleet a drone joined over a hotspot",
    ),
    (
        "ados-protocol/src/pairing_posture.rs",
        "load_pairing",
        "the pairing record",
    ),
    (
        "ados-protocol/src/sidecar.rs",
        "read_fresh_at",
        "the one sidecar reader",
    ),
    (
        "ados-radio/src/session_epoch.rs",
        "open",
        "the session epochs",
    ),
    (
        "ados-sensorhub-service/src/rig.rs",
        "load",
        "the sensor rig document",
    ),
    (
        "ados-supervisor/src/box_identity/hardware.rs",
        "load",
        "the hardware a device id was issued on",
    ),
    (
        "ados-supervisor/src/usb_rehome/camera/os.rs",
        "read_last_good",
        "a camera's last working USB port",
    ),
    (
        "ados-swarmbus/src/neighbors/replay.rs",
        "load",
        "the beacon replay window",
    ),
    (
        "ados-swarmbus/src/orders.rs",
        "load",
        "the last fleet orders",
    ),
    (
        "ados-tui/src/args.rs",
        "load_pairing_key",
        "the pairing record",
    ),
    ("ados-tui/src/prefs.rs", "load", "the console preferences"),
    (
        "ados-tui/src/settings/pages/sensors.rs",
        "load_rig",
        "a rig document the operator names",
    ),
    (
        "ados-vision-models/src/lib.rs",
        "list_custom",
        "the uploaded model list",
    ),
    (
        "ados-vision-models/src/registry.rs",
        "load_cached",
        "the model registry cache",
    ),
    (
        "ados-vision-models/src/types.rs",
        "registry_auth_header",
        "the pairing record",
    ),
    (
        "ados-protocol/src/radio_groups.rs",
        "read",
        "the radio groups, whose ports hold after the writer stops; read_fresh ages them",
    ),
];

/// `(file, why it renames)`.
pub const RENAMES: &[(&str, &str)] = &[
    (
        "ados-control/src/routes/vision_upload.rs",
        "moves a staged model file",
    ),
    (
        "ados-display-driver/src/fb_writer.rs",
        "published without ados-protocol",
    ),
    (
        "ados-groundlink/src/fleet.rs",
        "moves a corrupt registry aside",
    ),
    (
        "ados-hmi/src/affine/persist.rs",
        "published without ados-protocol",
    ),
    ("ados-installer/src/net.rs", "moves a downloaded artifact"),
    (
        "ados-installer/src/rollback/transaction.rs",
        "moves an unreadable transaction aside",
    ),
    (
        "ados-installer/src/steps/fetch_binaries/place.rs",
        "swaps a service binary",
    ),
    (
        "ados-installer/src/steps/npu_provision/rknn.rs",
        "places the NPU runtime library",
    ),
    (
        "ados-installer/src/steps/tile_pack.rs",
        "moves an unpacked map pack",
    ),
    (
        "ados-installer/src/steps/venv_agent/retain.rs",
        "swaps the Python environment",
    ),
    (
        "ados-installer/src/steps/venv_agent/staging.rs",
        "swaps the Python environment",
    ),
    (
        "ados-logd/src/daemon/startup.rs",
        "moves a corrupt store aside",
    ),
    ("ados-lora/src/ledger.rs", "published without ados-protocol"),
    (
        "ados-macpin/src/atomic.rs",
        "published without ados-protocol",
    ),
    (
        "ados-plugin-host/src/archive/payload.rs",
        "moves an unpacked payload",
    ),
    (
        "ados-plugin-host/src/download.rs",
        "moves a downloaded archive",
    ),
    (
        "ados-plugin-host/src/supervisor/payloads.rs",
        "moves a fetched payload",
    ),
    (
        "ados-plugin-host/src/supervisor/refresh.rs",
        "swaps a plugin directory",
    ),
    (
        "ados-plugin-host/src/supervisor/units.rs",
        "swaps a plugin directory",
    ),
    (
        "ados-plugin-host/src/token_secret.rs",
        "links the secret into place so two writers cannot both win",
    ),
    (
        "ados-protocol/src/relay_ticket/secret_store.rs",
        "links the secret into place so two writers cannot both win",
    ),
    ("ados-protocol/src/sidecar.rs", "the one atomic writer"),
    (
        "ados-vision-models/src/download.rs",
        "moves a downloaded model",
    ),
    ("ados-vision-models/src/refs.rs", "moves a copied model"),
];

/// `(file, what it binds)`: the only direct listeners. Everything else binds
/// through `ados_protocol::ipc`.
pub const BINDS: &[(&str, &str)] = &[
    (
        "ados-pilot/src/ipc.rs",
        "the command authority's own server",
    ),
    (
        "ados-groundlink/src/pairing/server.rs",
        "root-only: approve and revoke admit or eject relays",
    ),
    (
        "ados-protocol/src/ipc/listener.rs",
        "the operator-gated bind every daemon uses",
    ),
    ("ados-sdk/src/http.rs", "a plugin's own HTTP socket"),
    ("ados-time/src/lib.rs", "the simulated clock relay"),
    ("ados-video/src/tap.rs", "the vision tap ffmpeg writes to"),
];

/// Socket names other programs own.
pub const FOREIGN_SOCKETS: &[&str] = &["chrony.ados.sock"];
