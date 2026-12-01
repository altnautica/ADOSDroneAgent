"""Tests for the HAL board profiles and the board-sidecar reader.

Which board a node is gets resolved once, natively (``ados-hal-probe``'s
``board_sidecar``, with its own resolution tests over real device-tree
fingerprints); Python reads the published document through ``ados.hal.board``.
These tests cover the profile YAMLs and that reader.
"""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from ados.hal import board as board_mod
from ados.hal.detect import (
    BOARDS_DIR,
    BoardInfo,
    BoardProfile,
    apply_variant,
    known_board_stems,
    load_board_profile,
    load_board_profiles,
)

EXPECTED_PROFILES = sorted(f.name for f in BOARDS_DIR.glob("*.yaml"))


# ---------------------------------------------------------------------------
# YAML profiles load and validate via Pydantic
# ---------------------------------------------------------------------------
class TestBoardProfiles:
    def test_every_yaml_is_present_and_stems_are_the_override_grammar(self):
        """All YAML files must be present, and each must expose its stem."""
        actual = sorted(f.name for f in BOARDS_DIR.glob("*.yaml"))
        assert actual == EXPECTED_PROFILES
        # Sanity: at least the original 9 baseline boards are present.
        assert len(actual) >= 9
        # Every profile carries the filename stem the override grammar uses.
        assert known_board_stems() == sorted(f.stem for f in BOARDS_DIR.glob("*.yaml"))

    @pytest.mark.parametrize("filename", EXPECTED_PROFILES)
    def test_profile_loads_and_validates(self, filename: str):
        """Each YAML file must parse into a valid BoardProfile."""
        profile = load_board_profile(Path(filename).stem)
        assert profile is not None
        assert profile.stem == Path(filename).stem
        assert profile.name
        assert profile.vendor
        assert profile.soc
        assert profile.arch in ("aarch64", "armhf", "armv7l", "x86_64")
        assert isinstance(profile.default_tier, int)
        assert isinstance(profile.gpio_pins, list)
        assert isinstance(profile.uart_paths, list)
        assert isinstance(profile.hw_video_codecs, list)

    @pytest.mark.parametrize("filename", EXPECTED_PROFILES)
    def test_profile_has_new_fields(self, filename: str):
        """Every profile must have vendor, soc, arch, hw_video_codecs."""
        import yaml

        path = BOARDS_DIR / filename
        with open(path, encoding="utf-8") as f:
            data = yaml.safe_load(f)
        assert "vendor" in data
        assert "soc" in data
        assert "arch" in data
        assert "hw_video_codecs" in data

    def test_load_board_profiles_returns_all(self):
        profiles = load_board_profiles()
        assert len(profiles) == len(EXPECTED_PROFILES)
        for p in profiles:
            assert isinstance(p, BoardProfile)

    def test_non_generic_profiles_have_codecs(self):
        """Every board except the generic profiles should list at least one hw video codec."""
        for p in load_board_profiles():
            if p.name not in ("generic-arm64", "generic-x86_64"):
                assert len(p.hw_video_codecs) > 0, f"{p.name} has no hw_video_codecs"

    @pytest.mark.parametrize("stem", ["", "../etc/passwd", "no-such-board", "rock 5c"])
    def test_a_token_naming_no_profile_loads_nothing(self, stem: str):
        assert load_board_profile(stem) is None

    def test_no_two_profiles_claim_the_same_pattern(self):
        """A cheap structural guard: a literally duplicated pattern."""
        pattern_owners: dict[str, str] = {}
        for profile in load_board_profiles():
            for pat in {p.lower() for p in profile.model_patterns}:
                owner = pattern_owners.setdefault(pat, profile.name)
                assert owner == profile.name, f"Pattern '{pat}' claimed by '{owner}' and '{profile.name}'"

    def test_the_rock_5c_variant_names_its_own_soc(self):
        """One device tree, two SoC bins: the core count picks the variant."""
        lite_yaml = load_board_profile("rock-5c-lite")
        assert lite_yaml is not None
        lite = apply_variant(lite_yaml, 6)
        full = apply_variant(lite_yaml, 8)
        assert lite.soc == "RK3582"
        assert full.soc == "RK3588S2"
        assert full.name == "Radxa ROCK 5C (RK3588S2)"
        # The loaded profile keeps the file's own content.
        assert lite_yaml.soc == "RK3582"


# ---------------------------------------------------------------------------
# BoardInfo record
# ---------------------------------------------------------------------------
class TestBoardInfoFields:
    def test_new_fields_default(self):
        info = BoardInfo(
            name="test",
            model="test model",
            tier=2,
            ram_mb=2048,
            cpu_cores=4,
        )
        assert info.vendor == "unknown"
        assert info.soc == "unknown"
        assert info.arch == "aarch64"
        assert info.hw_video_codecs == []

    def test_to_dict_includes_new_fields(self):
        info = BoardInfo(
            name="test",
            model="m",
            tier=2,
            ram_mb=1024,
            cpu_cores=2,
            vendor="Xunlong",
            soc="RK3588S",
            arch="aarch64",
            hw_video_codecs=["h265_enc"],
        )
        d = info.to_dict()
        assert d["vendor"] == "Xunlong"
        assert d["soc"] == "RK3588S"
        assert d["arch"] == "aarch64"
        assert d["hw_video_codecs"] == ["h265_enc"]


# ---------------------------------------------------------------------------
# ados.hal.board: the sidecar reader
# ---------------------------------------------------------------------------
def _publish(tmp_path: Path, **doc: object) -> Path:
    path = tmp_path / "board.json"
    path.write_text(json.dumps(doc))
    return path


_ROCK5C_FULL = {
    "version": 1,
    "name": "Radxa ROCK 5C (RK3588S2)",
    "profile": "rock-5c-lite",
    "model": "Radxa ROCK 5C ",
    "tier": 4,
    "ram_mb": 16000,
    "cpu_cores": 8,
    "vendor": "Radxa",
    "soc": "RK3588S2",
    "arch": "aarch64",
    "hw_video_codecs": ["h264_enc"],
    "npu_tops": 6.0,
    "has_accelerator": True,
    "local_inference": "none",
    "buttons": None,
    "encoder": {"a": 130, "b": 133, "sw": 140},
    "has_local_inference": False,
}


class TestBoardSidecarReader:
    def test_an_absent_document_reads_as_no_board(self, tmp_path: Path):
        missing = tmp_path / "board.json"
        assert board_mod.read_fingerprint(missing) is None
        assert board_mod.current_board(missing) is None
        assert board_mod.current_profile(missing) is None

    def test_a_malformed_document_reads_as_no_board(self, tmp_path: Path):
        path = tmp_path / "board.json"
        path.write_text("{not json")
        assert board_mod.current_board(path) is None
        path.write_text(json.dumps({"name": "x"}))
        assert board_mod.current_board(path) is None

    def test_the_board_is_the_published_identity(self, tmp_path: Path):
        info = board_mod.current_board(_publish(tmp_path, **_ROCK5C_FULL))
        assert info is not None
        assert info.name == "Radxa ROCK 5C (RK3588S2)"
        assert info.profile == "rock-5c-lite"
        assert info.npu_tops == 6.0
        assert info.encoder is not None and info.encoder.pins() == [130, 133, 140]
        # The parity contract round-trips: every published key is the record's.
        assert {k: v for k, v in info.to_dict().items() if k in _ROCK5C_FULL} == {
            k: v for k, v in _ROCK5C_FULL.items() if k != "version"
        }

    def test_the_profile_is_the_named_yaml_with_the_variant_applied(self, tmp_path: Path):
        profile = board_mod.current_profile(_publish(tmp_path, **_ROCK5C_FULL))
        assert profile is not None
        assert profile.stem == "rock-5c-lite"
        assert profile.soc == "RK3588S2"
        assert profile.displays.supported

    def test_a_document_naming_no_profile_has_no_profile(self, tmp_path: Path):
        doc = {**_ROCK5C_FULL, "profile": "no-such-board"}
        assert board_mod.current_profile(_publish(tmp_path, **doc)) is None

    def test_the_default_path_is_the_run_dir_sidecar(self, tmp_path: Path, monkeypatch):
        monkeypatch.setattr(board_mod, "BOARD_JSON", _publish(tmp_path, **_ROCK5C_FULL))
        info = board_mod.current_board()
        assert info is not None and info.profile == "rock-5c-lite"
