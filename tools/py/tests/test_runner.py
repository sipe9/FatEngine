from pathlib import Path

from fetools import runner
from fetools.runner import (
    EXIT_DATA,
    RunResult,
    clean_exit_problems,
    failure_problems,
    map_signature,
    png_size,
)

MAP_LINE = (
    "2026-11-29T12:00:00Z  INFO fe_game: map loaded map=Maps/Boot "
    "guid=d6eaf7e1-21bb-4cc1-b6b4-7c95d4fb8be5 clear_color=[0.05, 0.07, 0.1]\n"
)


def test_png_size(tmp_path: Path) -> None:
    png = tmp_path / "a.png"
    png.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + b"\x00\x00\x00\x0dIHDR"
        + (640).to_bytes(4, "big")
        + (360).to_bytes(4, "big")
    )
    assert png_size(png) == (640, 360)
    other = tmp_path / "b.png"
    other.write_bytes(b"not a png at all, definitely not")
    assert png_size(other) is None
    assert png_size(tmp_path / "missing.png") is None


def test_map_signature() -> None:
    assert map_signature(MAP_LINE) == (
        "map=Maps/Boot guid=d6eaf7e1-21bb-4cc1-b6b4-7c95d4fb8be5 clear_color=[0.05, 0.07, 0.1]"
    )
    assert map_signature("no map here") is None


OK_LOG = "2026 INFO fe_game: shutdown complete ticks=60\n"


def test_clean_exit_with_logs() -> None:
    result = RunResult(0, OK_LOG, "", 0.1)
    assert clean_exit_problems(result, ticks=60, expect_logs=True) == []


def test_clean_exit_detects_problems() -> None:
    result = RunResult(1, "2026 ERROR fe_game: boom\n", "", 0.1)
    problems = clean_exit_problems(result, ticks=60, expect_logs=True)
    assert len(problems) == 3


def test_shipping_must_be_silent() -> None:
    assert clean_exit_problems(RunResult(0, "", "", 0.1), ticks=60, expect_logs=False) == []
    assert clean_exit_problems(RunResult(0, OK_LOG, "", 0.1), ticks=60, expect_logs=False)


def test_failure_expectations() -> None:
    result = RunResult(EXIT_DATA, "ERROR packaged content missing: x\n", "", 0.1)
    assert failure_problems(result, exit_code=EXIT_DATA, needle="content missing") == []
    panicked = RunResult(101, "thread 'main' panicked at x", "", 0.1)
    assert len(failure_problems(panicked, exit_code=EXIT_DATA, needle="content")) == 3


# Captured from SampleGame (editor-standalone) startup logs, plus the quoted form tracing uses
# for `&str` fields.
CAPTURED = (
    "2026-11-29T15:17:00.120000Z  INFO fe_game::shaders: shader library loaded "
    "name=Engine/Shaders/Fill entries=2 digest=9c41d2a07b3e5f18\n"
    "2026-11-29T15:17:00.130000Z  INFO fe_game::shaders: shader library loaded "
    'name="Engine/Shaders/Test/LayoutProbe" entries=1 digest=04aa61b2c3d4e5f6\n'
    "2026-11-29T15:17:00.100000Z  INFO fe_game: map loaded map=Maps/Boot "
    "guid=fd635dd1-2ec4-4b0d-aedf-6f2f98f34942 clear_color=[0.02, 0.05, 0.1]\n"
)


def test_shader_signatures_parse_plain_and_quoted_names() -> None:
    assert runner.shader_signatures(CAPTURED) == [
        "Engine/Shaders/Fill:2:9c41d2a07b3e5f18",
        "Engine/Shaders/Test/LayoutProbe:1:04aa61b2c3d4e5f6",
    ]


def test_content_signature_combines_map_and_shaders() -> None:
    signature = runner.content_signature(CAPTURED)
    assert signature is not None
    assert signature.startswith("map=Maps/Boot guid=")
    assert signature.endswith(
        "shaders: Engine/Shaders/Fill:2:9c41d2a07b3e5f18, "
        "Engine/Shaders/Test/LayoutProbe:1:04aa61b2c3d4e5f6"
    )
    assert runner.content_signature("no map line") is None
