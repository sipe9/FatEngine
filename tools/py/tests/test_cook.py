from pathlib import Path

import pytest

from fetools.cook import parse_output
from fetools.errors import FeError

FULL = """\
fe-cook: full cook (no cook database)
cooked: Maps/Boot
cooked: Maps/Second
fe-cook 0.1.0: 2 cooked, 0 up to date, 0 removed (8 jobs) -> C:\\out
"""

INCREMENTAL = """\
removed: Maps/Old
fe-cook 0.1.0: 0 cooked, 2 up to date, 1 removed (8 jobs) -> C:\\out
"""


def test_parse_full_cook() -> None:
    result = parse_output(Path("out"), FULL)
    assert result.cooked == ["Maps/Boot", "Maps/Second"]
    assert result.counts == (2, 0, 0)
    assert result.full_cook_reason == "no cook database"


def test_parse_incremental_cook() -> None:
    result = parse_output(Path("out"), INCREMENTAL)
    assert result.cooked == []
    assert result.removed == ["Maps/Old"]
    assert result.counts == (0, 2, 1)
    assert result.full_cook_reason is None


def test_unexpected_output_is_an_error() -> None:
    with pytest.raises(FeError):
        parse_output(Path("out"), "garbage")
