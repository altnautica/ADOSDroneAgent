//! The modulation each plane is started on.

use super::*;

/// The lanes that carry commands and the reports the ladder steps on keep the
/// floor rate on every tier the video reaches, a respawn on it included.
#[test]
fn control_mcs_never_follows_the_data_tier() {
    for mcs in [0, 3, 5, 7] {
        let cfg = data_cfg_from_retained(&WfbConfig::default(), 8, 10, mcs);
        let key = Path::new("/k");
        let link = link_id(1, 1);
        let rate = |args: &[String]| arg_after(args, "-M");
        let video = data_tx_args("wlan1", &cfg, key, link, EPOCH, RCV_BUF);
        assert_eq!(rate(&video), mcs.to_string());
        let floor = CONTROL_MCS.to_string();
        assert_eq!(rate(&tx_control_args("wlan1", key, link, EPOCH)), floor);
        assert_eq!(rate(&aux_tx_args("wlan1", &cfg, key, link, EPOCH)), floor);
    }
}

#[test]
fn aux_tx_args_honour_an_explicit_aux_mcs_override() {
    let cfg = WfbConfig {
        aux_mcs_index: Some(5),
        ..WfbConfig::default()
    };
    let a = aux_tx_args("wlan1", &cfg, Path::new("/k"), link_id(1, 1), EPOCH);
    assert_eq!(arg_after(&a, "-M"), "5");
}
