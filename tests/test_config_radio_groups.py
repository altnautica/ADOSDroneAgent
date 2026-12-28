"""The ``radio.groups`` list and an adapter's ``group``."""

import pytest
from pydantic import ValidationError

from ados.core.config import RadioConfig


def test_a_bare_config_offers_four_groups_on_separate_channels():
    groups = {g.id: g.channel for g in RadioConfig().groups}
    assert groups == {"g1": None, "g2": 153, "g3": 161, "g4": 165}


@pytest.mark.parametrize(
    "groups",
    [
        [{"id": "g1", "channel": 149}, {"id": "g1", "channel": 153}],
        [{"id": "g1", "channel": 149}, {"id": "g2", "channel": 149}],
        [{"id": "g2", "channel": 153}],
        [{"id": "g1", "channel": 14}],
        [{"id": "g5", "channel": 149}],
        [{"id": "g1"}, {"id": "g2"}],
    ],
)
def test_a_list_the_radio_could_not_run_is_refused(groups):
    with pytest.raises(ValidationError):
        RadioConfig(groups=groups)


def test_an_adapter_names_a_known_group_or_none():
    entry = {"match": {"usb_path": "1-1.2"}, "role": "rx"}
    config = RadioConfig(adapters=[entry, {**entry, "group": "g2"}])
    assert [a.group for a in config.adapters] == [None, "g2"]
    with pytest.raises(ValidationError):
        RadioConfig(adapters=[{**entry, "group": "g9"}])
