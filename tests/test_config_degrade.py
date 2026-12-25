"""An out-of-range value in config.yaml falls back to its default instead of
failing the whole load (every Python unit validates the file at startup)."""

from __future__ import annotations

from ados.core.config import config_errors, load_config


def test_out_of_range_leaves_fall_back_and_are_reported(tmp_path) -> None:
    path = tmp_path / "config.yaml"
    path.write_text(
        "video:\n  wfb:\n    tx_power_dbm: 0\n    channel: 149\n  camera:\n    bitrate_kbps: 100\n"
        "logging:\n  level: verbose\n",
        encoding="utf-8",
    )
    config = load_config(path)
    defaults = load_config(tmp_path / "absent.yaml")
    assert config_errors() == []
    config = load_config(path)
    errors = config_errors()
    assert config.video.wfb.tx_power_dbm == defaults.video.wfb.tx_power_dbm
    assert config.video.camera.bitrate_kbps == defaults.video.camera.bitrate_kbps
    assert config.logging.level == defaults.logging.level
    # The valid sibling in the same slice is kept.
    assert config.video.wfb.channel == 149
    assert {e.split(":", 1)[0] for e in errors} == {
        "video.wfb.tx_power_dbm",
        "video.camera.bitrate_kbps",
        "logging.level",
    }


def test_a_valid_file_reports_no_errors(tmp_path) -> None:
    path = tmp_path / "config.yaml"
    path.write_text("video:\n  wfb:\n    channel: 149\n", encoding="utf-8")
    load_config(path)
    assert config_errors() == []
