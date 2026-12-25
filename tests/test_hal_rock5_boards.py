"""ROCK 5B+ and ROCK 5C board profiles: sensor bindings.

Which profile a board resolves to is the native resolver's job (the
``ados-hal-probe`` board_sidecar tests cover the Radxa device-tree strings);
the bindings are asserted on the validated profile, the same object the
services read.
"""

from __future__ import annotations

import pytest

from tests.board_profile_schema import BoardProfile, apply_variant, load_board_profile


def _profile(stem: str) -> BoardProfile:
    profile = load_board_profile(stem)
    assert profile is not None
    return profile


class TestRock5CVariants:
    @pytest.mark.parametrize(
        "cpu_cores,name,soc",
        [
            (8, "Radxa ROCK 5C (RK3588S2)", "RK3588S2"),
            (6, "Radxa ROCK 5C Lite (RK3582)", "RK3582"),
        ],
    )
    def test_both_bins_share_one_profile(self, cpu_cores: int, name: str, soc: str):
        profile = apply_variant(_profile("rock-5c-lite"), cpu_cores)
        assert profile.name == name
        assert profile.soc == soc
        # The variant renames the part; the sensor bindings are the PCB's.
        assert profile.gnss is not None and profile.gnss.pps_gpio == 37
        assert profile.buttons is not None
        assert profile.battery_gauge is None


class TestRock5BPlusBindings:
    def test_both_csi_connectors_are_declared(self):
        cams = {c.id: c for c in _profile("rock-5b-plus").cameras.supported}
        assert set(cams) == {"csi-cam0", "csi-cam1"}
        assert cams["csi-cam0"].bus == "csi2_dphy0"
        assert cams["csi-cam1"].bus == "csi2_dphy1"
        for cam in cams.values():
            assert cam.type == "csi"
            assert cam.overlay_required
            assert cam.overlay_source == "bsp-disabled"
            assert cam.overlay_ref is not None
            assert cam.overlay_ref.startswith("rock-5b-plus-cam")
        assert _profile("rock-5b-plus").video.csi_ports == 2

    def test_gnss_is_the_header_uart_with_a_pps_line(self):
        gnss = _profile("rock-5b-plus").gnss
        assert gnss is not None
        assert gnss.transport == "serial"
        assert gnss.device == "/dev/ttyS7"
        # GPIO3_A4, header pin 16: bank 3, line 4.
        assert gnss.pps_gpio == 100
        assert divmod(gnss.pps_gpio, 32) == (3, 4)

    def test_sensor_hub_is_the_hub_firmware_id(self):
        hub = _profile("rock-5b-plus").sensor_hub
        assert hub is not None
        assert hub.usb_vid_pid.lower() == "1209:ad05"

    def test_no_board_level_battery_gauge(self):
        """The shunt belongs to the rig, so the board carries no gauge default."""
        assert _profile("rock-5b-plus").battery_gauge is None

    def test_buttons_are_header_gpio_numbers_clear_of_bound_lines(self):
        profile = _profile("rock-5b-plus")
        assert profile.buttons is not None
        # Header pins 29/31/33/35: GPIO1_D7, GPIO1_B7, GPIO3_A7, GPIO3_B6.
        assert profile.buttons.pins() == [63, 47, 103, 110]
        assert [divmod(p, 32) for p in profile.buttons.pins()] == [
            (1, 31),
            (1, 15),
            (3, 7),
            (3, 14),
        ]
        # Debug console, I2C8_M4, GNSS UART7_M1, SPI0_M2 panel lines, PPS.
        assert set(profile.reserved_lines()) >= {
            13, 14, 115, 114, 113, 112, 42, 41, 43, 44, 45, 100,
        }
        assert not set(profile.buttons.pins()) & set(profile.reserved_lines())

    def test_encoder_is_on_free_header_gpio_numbers(self):
        profile = _profile("rock-5b-plus")
        assert profile.encoder is not None and profile.buttons is not None
        # Header pins 36/38/40: GPIO3_B1, GPIO3_B2, GPIO3_B3.
        assert profile.encoder.pins() == [105, 106, 107]
        assert [divmod(p, 32) for p in profile.encoder.pins()] == [(3, 9), (3, 10), (3, 11)]
        assert not set(profile.encoder.pins()) & set(profile.reserved_lines())
        assert not set(profile.encoder.pins()) & set(profile.buttons.pins())

    def test_no_header_uart_is_offered_as_a_flight_controller(self):
        """The GNSS UART must never be probed as an FC link."""
        profile = _profile("rock-5b-plus")
        assert profile.uart_paths == []
        assert all(i.type == "usb-acm" for i in profile.flight_controller.interfaces)


class TestRock5CBindings:
    def test_single_csi_connector(self):
        cams = _profile("rock-5c-lite").cameras.supported
        assert [c.id for c in cams] == ["csi-cam0"]
        assert cams[0].bus == "csi2_dphy0"
        assert cams[0].overlay_ref == "rock-5a-radxa-camera-4k"

    def test_gnss_is_uart8_with_a_pps_line(self):
        gnss = _profile("rock-5c-lite").gnss
        assert gnss is not None
        assert gnss.transport == "serial"
        assert gnss.device == "/dev/ttyS8"
        # GPIO1_A5, header pin 16: bank 1, line 5.
        assert divmod(gnss.pps_gpio or 0, 32) == (1, 5)

    def test_no_board_level_battery_gauge(self):
        assert _profile("rock-5c-lite").battery_gauge is None

    def test_buttons_are_header_gpio_numbers_clear_of_bound_lines(self):
        profile = _profile("rock-5c-lite")
        assert profile.buttons is not None
        # Header pins 29/31/33/35: GPIO1_B2, GPIO1_B1, GPIO1_B4, GPIO4_A0.
        assert profile.buttons.pins() == [42, 41, 44, 128]
        assert not set(profile.buttons.pins()) & set(profile.reserved_lines())

    def test_encoder_is_on_free_header_gpio_numbers(self):
        profile = _profile("rock-5c-lite")
        assert profile.encoder is not None and profile.buttons is not None
        # Header pins 36/38/15: GPIO4_A2, GPIO4_A5, GPIO4_B4.
        assert profile.encoder.pins() == [130, 133, 140]
        assert [divmod(p, 32) for p in profile.encoder.pins()] == [(4, 2), (4, 5), (4, 12)]
        assert not set(profile.encoder.pins()) & set(profile.reserved_lines())
        assert not set(profile.encoder.pins()) & set(profile.buttons.pins())

    def test_encoder_avoids_every_display_pin(self):
        profile = _profile("rock-5c-lite")
        assert profile.encoder is not None
        encoder = set(profile.encoder.pins())
        for display in profile.displays.supported:
            pins = list(display.gpio.values())
            if display.touch is not None:
                pins.append(display.touch.irq)
            for gpio in pins:
                assert gpio.header_pin not in (36, 38, 15), f"{display.id} {gpio.pin}"
                bank, rest = gpio.pin.removeprefix("GPIO").split("_")
                number = int(bank) * 32 + "ABCD".index(rest[0]) * 8 + int(rest[1:])
                assert number not in encoder, f"{display.id} {gpio.pin}"

    def test_every_panel_gpio_is_a_reserved_line(self):
        """The display bindings name pins as GPIO<bank>_<group><index>; each must
        be reserved so a button can never take it."""
        profile = _profile("rock-5c-lite")
        reserved = set(profile.reserved_lines())
        for display in profile.displays.supported:
            pins = list(display.gpio.values())
            if display.touch is not None:
                pins.append(display.touch.irq)
            for gpio in pins:
                bank, rest = gpio.pin.removeprefix("GPIO").split("_")
                number = int(bank) * 32 + "ABCD".index(rest[0]) * 8 + int(rest[1:])
                assert number in reserved, f"{display.id} {gpio.pin} ({number})"

    def test_no_sensor_hub_is_declared(self):
        assert _profile("rock-5c-lite").sensor_hub is None


class TestButtonValidation:
    _BASE = {
        "name": "Test",
        "reserved_gpio": [{"gpio": 13, "header_pin": 8, "use": "console"}],
        "gnss": {"transport": "serial", "pps_gpio": 100},
    }

    def test_clear_buttons_load(self):
        profile = BoardProfile(
            **self._BASE, buttons={"up": 63, "down": 47, "select": 103, "back": 110}
        )
        assert profile.reserved_lines() == [13, 100]

    @pytest.mark.parametrize(
        ("buttons", "message"),
        [
            ({"up": 13, "down": 47, "select": 103, "back": 110}, "13 is a reserved"),
            ({"up": 63, "down": 100, "select": 103, "back": 110}, "100 is a reserved"),
            ({"up": 63, "down": 63, "select": 103, "back": 110}, "63 is declared twice"),
        ],
    )
    def test_a_button_on_a_bound_line_is_rejected(self, buttons, message):
        with pytest.raises(ValueError, match=message):
            BoardProfile(**self._BASE, buttons=buttons)

    def test_a_board_without_an_encoder_loads(self):
        assert BoardProfile(**self._BASE).encoder is None

    def test_a_clear_encoder_loads(self):
        profile = BoardProfile(
            **self._BASE,
            buttons={"up": 63, "down": 47, "select": 103, "back": 110},
            encoder={"a": 105, "b": 106, "sw": 107},
        )
        assert profile.encoder is not None
        assert profile.encoder.pins() == [105, 106, 107]

    @pytest.mark.parametrize(
        ("encoder", "message"),
        [
            ({"a": 13, "b": 106, "sw": 107}, "encoder gpio 13 is a reserved"),
            ({"a": 105, "b": 100, "sw": 107}, "encoder gpio 100 is a reserved"),
            ({"a": 105, "b": 105, "sw": 107}, "encoder gpio 105 is declared twice"),
            ({"a": 105, "b": 106, "sw": 110}, "encoder gpio 110 is declared twice"),
        ],
    )
    def test_an_encoder_on_a_bound_line_is_rejected(self, encoder, message):
        with pytest.raises(ValueError, match=message):
            BoardProfile(
                **self._BASE,
                buttons={"up": 63, "down": 47, "select": 103, "back": 110},
                encoder=encoder,
            )

    def test_an_incomplete_encoder_is_rejected(self):
        with pytest.raises(ValueError):
            BoardProfile(**self._BASE, encoder={"a": 105, "b": 106})

    @pytest.mark.parametrize(
        "gauge",
        [
            {"type": "ina226", "i2c_bus": 8, "addr": 64},
            {"type": "ina226", "i2c_bus": 8, "addr": 64, "shunt_ohm": 0.001},
            {"type": "ina226", "i2c_bus": 8, "addr": 64, "max_current_a": 30.0},
            {
                "type": "ina226",
                "i2c_bus": 8,
                "addr": 64,
                "shunt_ohm": 0.0,
                "max_current_a": 30.0,
            },
        ],
    )
    def test_a_gauge_without_its_shunt_values_is_rejected(self, gauge):
        with pytest.raises(ValueError):
            BoardProfile(name="Test", battery_gauge=gauge)
