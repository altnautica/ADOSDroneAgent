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


def test_the_api_publishes_reset_values_and_clears_them_when_clean(tmp_path) -> None:
    import json
    import os

    from ados.api.runtime import StandaloneApiRuntime
    from ados.core._contracts_generated import SIDECAR_VERSIONS

    cfg = tmp_path / "config.yaml"
    cfg.write_text(f"pairing:\n  state_path: {tmp_path / 'pairing.json'}\n", encoding="utf-8")
    run = tmp_path / "run"
    run.mkdir()

    class _Log:
        def info(self, *a, **k) -> None: ...

        def warning(self, *a, **k) -> None: ...

    runtime = StandaloneApiRuntime(load_config(cfg), None, _Log(), config_path=cfg, status_dir=run)
    sidecar = run / "config-status-api.json"

    def _rewrite(text: str) -> None:
        cfg.write_text(text, encoding="utf-8")
        st = cfg.stat()
        os.utime(cfg, ns=(st.st_atime_ns, st.st_mtime_ns + 1_000_000))

    _rewrite(f"pairing:\n  state_path: {tmp_path / 'pairing.json'}\nvideo:\n  wfb:\n    tx_power_dbm: 0\n")
    assert runtime.config.video.wfb.tx_power_dbm >= 1
    doc = json.loads(sidecar.read_text())
    assert doc["version"] == SIDECAR_VERSIONS["config-status"]
    assert doc["service"] == "api"
    assert doc["error"].startswith("video.wfb.tx_power_dbm:")

    _rewrite(f"pairing:\n  state_path: {tmp_path / 'pairing.json'}\nvideo:\n  wfb:\n    tx_power_dbm: 5\n")
    assert runtime.config.video.wfb.tx_power_dbm == 5
    assert json.loads(sidecar.read_text())["error"] is None
