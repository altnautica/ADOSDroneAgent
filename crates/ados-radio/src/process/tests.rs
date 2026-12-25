use super::*;
use ados_link_model::config::{link_id, FLEET_MAX_SLOTS, SLOT_GROUND};

mod link_ids;
mod rates;

const EPOCH: u64 = 1_800_000_000;
/// The ingress queue the data transmitter is given.
const RCV_BUF: u32 = 150_000;

/// A plane that writes more than a pipe's worth of stderr must keep running
/// to completion. `wfb_tx` prints a dropped-packets line every stats interval
/// while congested; with stderr on an undrained pipe it blocks in
/// `fprintf(stderr)` once 64 KiB accumulate and stops transmitting.
#[cfg(unix)]
#[tokio::test]
async fn a_plane_never_blocks_on_its_own_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("plane.log");
    let args = vec![
        "-c".to_string(),
        "head -c 262144 /dev/zero >&2; exit 0".to_string(),
    ];
    let mut p = WfbProcess::spawn_in_group("sh", &args, log.to_str().unwrap())
        .await
        .unwrap();
    let exited = tokio::time::timeout(std::time::Duration::from_secs(10), p.child.wait())
        .await
        .expect("a plane writing 256 KiB of stderr must not block");
    assert!(exited.unwrap().success());
    assert_eq!(std::fs::metadata(&log).unwrap().len(), 262_144);
}

/// Capping a running plane's log empties it for good: the plane keeps
/// writing at the new end of the file rather than at its old offset, which
/// would leave the file as large as before with a hole at the front.
#[cfg(unix)]
#[tokio::test]
async fn a_capped_log_restarts_small_under_a_running_plane() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("plane.log");
    let go = dir.path().join("go");
    let script = format!(
        "head -c 4096 /dev/zero >&2; while [ ! -e '{}' ]; do sleep 0.02; done; \
         head -c 10 /dev/zero >&2",
        go.display()
    );
    let args = vec!["-c".to_string(), script];
    let mut p = WfbProcess::spawn_in_group("sh", &args, log.to_str().unwrap())
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::fs::metadata(&log).unwrap().len() < 4096 {
        assert!(
            std::time::Instant::now() < deadline,
            "the plane never wrote"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        !cap_log(&log, 4096).await.unwrap(),
        "at the cap is not over it"
    );
    assert!(cap_log(&log, 1024).await.unwrap());
    std::fs::write(&go, b"").unwrap();
    let exited = tokio::time::timeout(std::time::Duration::from_secs(10), p.child.wait())
        .await
        .expect("the plane finishes");
    assert!(exited.unwrap().success());
    assert_eq!(std::fs::metadata(&log).unwrap().len(), 10);
}

/// A transmitter's own per-second stats lines accumulate into its plane's
/// totals: the lines themselves (the loop is turning) and the per-interval
/// ingress and injection bytes, summed.
#[tokio::test]
async fn tx_plane_stats_lines_accumulate_into_the_plane_totals() {
    let mut child = tokio::process::Command::new("sh")
        .args([
            "-c",
            "printf '1\\tPKT\\t0:2:200:2:230:0:0\\nSession restarted\\n2\\tPKT\\t0:4:100:1:115:3:0\\n'",
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stats = Arc::new(TxPlaneCounters::default());
    tx_stats_reader_loop(child.stdout.take().unwrap(), stats.clone()).await;
    let _ = child.wait().await;
    assert_eq!(
        stats.totals(),
        TxPlaneTotals {
            lines: 2,
            packets_in: 6,
            packets_dropped: 3,
            bytes_in: 300,
            bytes_injected: 345,
        }
    );
}

/// Read the value following `flag` in an arg vector.
fn arg_after(args: &[String], flag: &str) -> String {
    args[args.iter().position(|x| x == flag).unwrap() + 1].clone()
}

/// The wfb-ng `channel_id` an arg vector resolves to:
/// `(link_id << 8) + radio_port`. This is the value `rx.cpp` compiles into
/// its per-instance BPF, so two arg vectors sharing one is two transmitters
/// thrashing each other's FEC decoder.
fn channel_id_of(args: &[String]) -> u64 {
    let link: u64 = arg_after(args, "-i").parse().unwrap();
    let port: u64 = arg_after(args, "-p").parse().unwrap();
    (link << 8) + port
}

/// Every `wfb_tx` plane binds a management socket, and each one's `-C` port
/// MUST be `control_port` of that plane's own `-p` radio port. A drift here
/// would send a data-plane retune to the control plane's transmitter — the
/// video would keep its old rate while HopAck traffic silently changed rung.
/// The three `wfb_rx` builders are deliberately excluded: `-C` is a `wfb_tx`
/// flag and `wfb_rx` would reject it.
#[test]
fn every_tx_plane_binds_its_own_management_port() {
    let cfg = WfbConfig::default();
    let key = Path::new("/etc/ados/wfb/tx.key");
    let planes = [
        data_tx_args("wlan1", &cfg, key, link_id(1, 3), EPOCH, RCV_BUF),
        tx_control_args("wlan1", key, link_id(1, 3), EPOCH),
        aux_tx_args("wlan1", &cfg, key, link_id(1, 3), EPOCH),
    ];
    let mut seen = Vec::new();
    for args in &planes {
        let radio_port: u8 = arg_after(args, "-p").parse().unwrap();
        let ctl: u16 = arg_after(args, "-C").parse().unwrap();
        assert_eq!(
            ctl,
            crate::tx_cmd::control_port(radio_port),
            "radio port {radio_port} bound the wrong management port"
        );
        seen.push(ctl);
    }
    // And no two planes share one, or a retune would hit both.
    seen.sort_unstable();
    let uniq = seen.len();
    seen.dedup();
    assert_eq!(seen.len(), uniq, "two tx planes share a management port");
    // The data plane is the one the adaptive ladder drives.
    assert_eq!(
        crate::tx_cmd::control_port(DATA_RADIO_PORT),
        arg_after(&planes[0], "-C").parse::<u16>().unwrap()
    );
}

/// The two `wfb_rx` builders must NOT carry `-C`.
#[test]
fn receive_planes_carry_no_management_port() {
    let cfg = WfbConfig::default();
    let key = Path::new("/etc/ados/wfb/rx.key");
    for args in [
        rx_control_args("wlan1", key, link_id(1, 0), EPOCH),
        aux_rx_args("wlan1", &cfg, key, link_id(1, 0), EPOCH),
    ] {
        assert!(
            !args.iter().any(|a| a == "-C"),
            "wfb_rx has no -C option: {args:?}"
        );
    }
}

#[test]
fn respawn_data_cfg_reuses_retained_tunables_not_boot_config() {
    // Boot config carries the default tier (k=8, n=12, mcs=1). The live data
    // plane has since moved to a manual / adaptive tier (k=4, n=8, mcs=5). A
    // whole-group respawn (a channel hop) must spawn the data plane from the
    // RETAINED tier, not silently revert it to the boot config.
    let boot = WfbConfig {
        fec_k: 8,
        fec_n: 12,
        mcs_index: 1,
        channel: 149,
        ..WfbConfig::default()
    };
    let data_cfg = data_cfg_from_retained(&boot, 4, 8, 5);
    // The data tier is the retained trio.
    assert_eq!(data_cfg.fec_k, 4);
    assert_eq!(data_cfg.fec_n, 8);
    assert_eq!(data_cfg.mcs_index, 5);
    // Everything else still comes from the boot config (channel preserved).
    assert_eq!(data_cfg.channel, 149);
    // The data-plane args carry the retained trio, not the boot defaults.
    let args = data_tx_args(
        "wlan1",
        &data_cfg,
        Path::new("/etc/ados/wfb/tx.key"),
        link_id(1, 3),
        EPOCH,
        RCV_BUF,
    );
    assert_eq!(arg_after(&args, "-k"), "4");
    assert_eq!(arg_after(&args, "-n"), "8");
    assert_eq!(arg_after(&args, "-M"), "5");
}

#[test]
fn data_tx_args_layout() {
    let cfg = WfbConfig::default();
    let a = data_tx_args(
        "wlan1",
        &cfg,
        Path::new("/etc/ados/wfb/tx.key"),
        link_id(1, 3),
        EPOCH,
        RCV_BUF,
    );
    assert_eq!(
        a,
        vec![
            "-p",
            "0",
            "-i",
            "259", // link_id(1, 3) = (1 << 8) | 3
            "-C",
            "8000", // TX_CMD_PORT_BASE + radio_port 0
            "-u",
            "5600",
            "-R",
            "150000",
            "-K",
            "/etc/ados/wfb/tx.key",
            "-e",
            "1800000000",
            "-k",
            "8",
            "-n",
            "12",
            "-B",
            "20",
            "-M",
            "1",
            "wlan1"
        ]
    );
}

#[test]
fn tx_control_args_layout() {
    // wfb_tx -p 1 -i <link> -C 8001 -u 5803 -K <key> -k 1 -n 2 -B 20 -M 1 <iface>
    let a = tx_control_args(
        "wlan1",
        Path::new("/etc/ados/wfb/tx.key"),
        link_id(1, 3),
        EPOCH,
    );
    assert_eq!(
        a,
        vec![
            "-p",
            "1",
            "-i",
            "259",
            "-C",
            "8001", // TX_CMD_PORT_BASE + radio_port 1
            "-u",
            "5803",
            "-K",
            "/etc/ados/wfb/tx.key",
            "-e",
            "1800000000",
            "-k",
            "1",
            "-n",
            "2",
            "-B",
            "20",
            "-M",
            "1",
            "wlan1"
        ]
    );
}

#[test]
fn rx_control_args_layout() {
    // wfb_rx -p 1 -i <ground link> -c 127.0.0.1 -u 5810 -K <key> -l 1000 <iface>
    let a = rx_control_args(
        "wlan1",
        Path::new("/etc/ados/wfb/tx.key"),
        link_id(1, SLOT_GROUND),
        EPOCH,
    );
    assert_eq!(
        a,
        vec![
            "-p",
            "1",
            "-i",
            "256", // link_id(1, 0) — the shared uplink, not this drone's slot
            "-c",
            "127.0.0.1",
            "-u",
            "5810",
            "-K",
            "/etc/ados/wfb/tx.key",
            "-e",
            "1800000000",
            "-l",
            "1000",
            "wlan1"
        ]
    );
}

#[test]
fn fec_ratio_guard_rejects_degenerate_ratios() {
    // Valid: positive k with at least one parity shard.
    assert!(fec_ratio_valid(8, 12));
    assert!(fec_ratio_valid(8, 10));
    assert!(fec_ratio_valid(1, 2));
    // k = 0 is rejected.
    assert!(!fec_ratio_valid(0, 4));
    // n <= k is rejected (no parity shards).
    assert!(!fec_ratio_valid(8, 8));
    assert!(!fec_ratio_valid(8, 4));
}

#[test]
fn mcs_guard_accepts_0_through_7() {
    for mcs in 0..=7u8 {
        assert!(mcs_index_valid(mcs), "mcs {mcs} should be valid");
    }
    assert!(!mcs_index_valid(8));
    assert!(!mcs_index_valid(255));
}

#[test]
fn data_tx_args_track_set_fec_inputs() {
    // The data-tx args must carry whatever (k, n, mcs) trio is asked for, so
    // a respawn after set_fec/set_mcs injects the new tunables. This proves
    // the arg wiring the respawn relies on, without spawning a process.
    let cfg = WfbConfig {
        fec_k: 8,
        fec_n: 10,
        mcs_index: 5,
        ..WfbConfig::default()
    };
    let a = data_tx_args(
        "wlan1",
        &cfg,
        Path::new("/etc/ados/wfb/tx.key"),
        link_id(1, 1),
        EPOCH,
        RCV_BUF,
    );
    assert_eq!(arg_after(&a, "-k"), "8");
    assert_eq!(arg_after(&a, "-n"), "10");
    assert_eq!(arg_after(&a, "-M"), "5");
}

#[test]
fn manual_tier_validation_rejects_bad_inputs() {
    // The manual-tier setter gates on the SAME guards as set_mcs + set_fec
    // before it touches the data plane: an out-of-range MCS or an invalid FEC
    // ratio must be rejected up front so a respawn never carries bad args.
    // Exercise the two guard predicates the setter calls (no process spawn).
    assert!(mcs_index_valid(5) && fec_ratio_valid(8, 10)); // a valid trio
    assert!(!mcs_index_valid(9)); // MCS out of the 0..=7 range
    assert!(!fec_ratio_valid(8, 8)); // no parity shard
    assert!(!fec_ratio_valid(0, 4)); // zero data shards
}

#[test]
fn control_planes_use_lighter_fec_than_data() {
    let cfg = WfbConfig::default();
    let link = link_id(1, 1);
    let data = data_tx_args("wlan1", &cfg, Path::new("/k"), link, EPOCH, RCV_BUF);
    let ctrl = tx_control_args("wlan1", Path::new("/k"), link, EPOCH);
    // data plane: k=8 n=12; control plane: k=1 n=2.
    assert_eq!(arg_after(&data, "-k"), "8");
    assert_eq!(arg_after(&ctrl, "-k"), "1");
}

#[test]
fn aux_tx_args_use_radio_id_2_and_aux_port_and_fec() {
    // The aux tx must sit on radio_id 2 (separate from data 0 / control 1)
    // with the aux ingress port and the light aux FEC.
    let cfg = WfbConfig::default();
    let a = aux_tx_args(
        "wlan1",
        &cfg,
        Path::new("/etc/ados/wfb/tx.key"),
        link_id(1, 1),
        EPOCH,
    );
    assert_eq!(arg_after(&a, "-p"), "2");
    assert_eq!(arg_after(&a, "-u"), cfg.aux_tx_port.to_string());
    assert_eq!(arg_after(&a, "-k"), cfg.aux_fec_k.to_string());
    assert_eq!(arg_after(&a, "-n"), cfg.aux_fec_n.to_string());
    assert_eq!(a.last().unwrap(), "wlan1");
}

#[test]
fn aux_rx_args_use_radio_id_3_and_loopback_reemit() {
    // The aux rx must sit on radio_id 3 and re-emit on loopback at the aux rx
    // port — distinct from the aux tx ingress so receive can't feed transmit.
    let cfg = WfbConfig::default();
    let a = aux_rx_args(
        "wlan1",
        &cfg,
        Path::new("/etc/ados/wfb/tx.key"),
        link_id(1, SLOT_GROUND),
        EPOCH,
    );
    assert_eq!(arg_after(&a, "-p"), "3");
    assert_eq!(arg_after(&a, "-c"), "127.0.0.1");
    assert_eq!(arg_after(&a, "-u"), cfg.aux_rx_port.to_string());
    // The re-emit port differs from the tx ingress.
    assert_ne!(cfg.aux_rx_port, cfg.aux_tx_port);
}

#[test]
fn aux_radio_ids_never_collide_with_data_or_control_planes() {
    // The four wfb planes claim four distinct radio_ids on the shared adapter:
    // data 0, control 1, aux tx 2, aux rx 3. A collision would corrupt one
    // plane's frames, so this is a hard invariant.
    let cfg = WfbConfig::default();
    let key = Path::new("/k");
    let own = link_id(1, 1);
    let up = link_id(1, SLOT_GROUND);
    let ids = [
        arg_after(&data_tx_args("wlan1", &cfg, key, own, EPOCH, RCV_BUF), "-p"),
        arg_after(&tx_control_args("wlan1", key, own, EPOCH), "-p"),
        arg_after(&aux_tx_args("wlan1", &cfg, key, own, EPOCH), "-p"),
        arg_after(&aux_rx_args("wlan1", &cfg, key, up, EPOCH), "-p"),
    ];
    for i in 0..ids.len() {
        for j in (i + 1)..ids.len() {
            assert_ne!(ids[i], ids[j], "radio_id collision between planes");
        }
    }
}

#[test]
fn aux_settings_round_trip_through_a_cfg_view() {
    // The retained aux settings rebuild a cfg view that reproduces the same
    // aux args on a respawn — the channel-hop preservation path.
    let s = AuxSettings {
        tx_port: 5620,
        rx_port: 5621,
        fec_k: 2,
        fec_n: 4,
        mcs_index: 3,
    };
    let cfg = s.to_cfg();
    let a = aux_tx_args("wlan1", &cfg, Path::new("/k"), link_id(1, 1), EPOCH);
    assert_eq!(arg_after(&a, "-u"), "5620");
    assert_eq!(arg_after(&a, "-k"), "2");
    assert_eq!(arg_after(&a, "-n"), "4");
    assert_eq!(arg_after(&a, "-M"), "3");
    let r = aux_rx_args(
        "wlan1",
        &cfg,
        Path::new("/k"),
        link_id(1, SLOT_GROUND),
        EPOCH,
    );
    assert_eq!(arg_after(&r, "-u"), "5621");
}

#[test]
fn every_plane_carries_its_session_epoch() {
    // A transmitter without `-e` starts at epoch 0, which every receiver that
    // ever accepted a session refuses; a receiver without it forgets its floor.
    let cfg = WfbConfig::default();
    let key = Path::new("/k");
    for args in [
        data_tx_args("wlan1", &cfg, key, 0x0101, 7, RCV_BUF),
        tx_control_args("wlan1", key, 0x0101, 7),
        aux_tx_args("wlan1", &cfg, key, 0x0101, 7),
        rx_control_args("wlan1", key, 0x0100, 7),
        aux_rx_args("wlan1", &cfg, key, 0x0100, 7),
    ] {
        assert_eq!(arg_after(&args, "-e"), "7", "{args:?}");
    }
}
