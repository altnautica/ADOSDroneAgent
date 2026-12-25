"""The board profile model."""

from __future__ import annotations

from pydantic import BaseModel, Field, model_validator

from tests.board_profile_schema.bindings import (
    BatteryGaugeBinding,
    BoardVariant,
    ButtonPins,
    EncoderPins,
    GnssBinding,
    GpioButton,
    GpioOutput,
    ImuBinding,
    ReservedGpio,
    SensorHubBinding,
)
from tests.board_profile_schema.sections import (
    CamerasSection,
    ComputeSection,
    DisplaysSection,
    FlightControllerSection,
    RadiosSection,
    VideoSection,
)


class BoardProfile(BaseModel):
    """Pydantic model for YAML board profile validation."""

    name: str
    vendor: str = "unknown"
    soc: str = "unknown"
    arch: str = "aarch64"
    model_patterns: list[str] = []
    default_tier: int = 2
    gpio_pins: list[int] = []
    gpio_outputs: list[GpioOutput] = Field(default_factory=list)
    gpio_buttons: list[GpioButton] = Field(default_factory=list)
    buttons: ButtonPins | None = None
    encoder: EncoderPins | None = None
    uart_paths: list[str] = []
    hw_video_codecs: list[str] = []

    # Optional field. Defaults to None so existing YAMLs without it load
    # unchanged.
    min_kernel_version: str | None = None

    # Optional displays section consumed by the LCD-overlay installer and
    # by the renderer-adapter UI service. Boards without any local display
    # leave this absent and resolve to an empty supported list.
    displays: DisplaysSection = Field(default_factory=DisplaysSection)

    # Optional declarative hardware sections consumed by the universal
    # provisioner (install-time) and the camera/radio/FC services (runtime).
    # All default empty so boards that omit them load unchanged.
    video: VideoSection = Field(default_factory=VideoSection)
    compute: ComputeSection = Field(default_factory=ComputeSection)
    cameras: CamerasSection = Field(default_factory=CamerasSection)
    radios: RadiosSection = Field(default_factory=RadiosSection)
    flight_controller: FlightControllerSection = Field(default_factory=FlightControllerSection)
    variants: list[BoardVariant] = Field(default_factory=list)

    # Optional sensor bindings for capture rigs and gauge-equipped boards.
    # Absent on boards that carry none of them.
    imu: ImuBinding | None = None
    gnss: GnssBinding | None = None
    sensor_hub: SensorHubBinding | None = None
    battery_gauge: BatteryGaugeBinding | None = None

    # GPIO lines bound to something other than a button (buses, the debug
    # console, panel control lines). The GNSS PPS line counts as reserved too.
    reserved_gpio: list[ReservedGpio] = Field(default_factory=list)

    # The profile's YAML filename stem (``cubie-a7s``, ``rock-5c-lite``). Not a
    # YAML key: the profile loader stamps it from the file name, and it is
    # the ONE canonical token ``/etc/ados/board_override`` accepts.
    stem: str = ""

    def reserved_lines(self) -> list[int]:
        """Every GPIO number bound to something other than a button."""
        lines = {r.gpio for r in self.reserved_gpio}
        if self.gnss is not None and self.gnss.pps_gpio is not None:
            lines.add(self.gnss.pps_gpio)
        return sorted(lines)

    @model_validator(mode="after")
    def _panel_inputs_clear_of_reserved_lines(self) -> BoardProfile:
        declared: list[tuple[str, int]] = []
        if self.buttons is not None:
            declared += [("button", p) for p in self.buttons.pins()]
        if self.encoder is not None:
            declared += [("encoder", p) for p in self.encoder.pins()]
        reserved = set(self.reserved_lines())
        seen: set[int] = set()
        for role, pin in declared:
            if pin in seen:
                raise ValueError(f"{role} gpio {pin} is declared twice")
            if pin in reserved:
                raise ValueError(f"{role} gpio {pin} is a reserved line")
            seen.add(pin)
        return self
