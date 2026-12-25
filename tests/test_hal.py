"""Tests for the HAL board profile YAMLs.

Which board a node is gets resolved natively (``ados-hal-probe``'s
``board_sidecar``, with its own resolution tests over real device-tree
fingerprints); these tests cover the profiles it reads.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from tests.board_profile_schema import (
    BOARDS_DIR,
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

    def test_the_panel_pins_are_the_wired_ones(self):
        cm5 = load_board_profile("cm5")
        assert cm5 is not None and cm5.buttons is None and cm5.encoder is None

        rpi4 = load_board_profile("rpi4b")
        assert rpi4 is not None and rpi4.buttons is not None
        assert rpi4.buttons.model_dump() == {"up": 5, "down": 6, "select": 13, "back": 19}

        rock5c = load_board_profile("rock-5c-lite")
        assert rock5c is not None and rock5c.encoder is not None
        assert rock5c.encoder.model_dump() == {"a": 130, "b": 133, "sw": 140}
