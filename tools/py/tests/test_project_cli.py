from pathlib import Path

import pytest

from fetools import project
from fetools.cli import build_parser, main
from fetools.errors import FeError


def test_parse_valid_project(tmp_path: Path) -> None:
    pdir = tmp_path / "Game"
    data: dict[str, object] = {"project": {"name": "Game", "guid": "g", "startup_map": "Maps/Boot"}}
    proj = project.parse(data, pdir, pdir / "Game.fproject")
    assert proj.name == "Game"
    assert proj.manifest == pdir / "Cargo.toml"


@pytest.mark.parametrize(
    "section",
    [
        {"name": "Other", "guid": "g", "startup_map": "m"},
        {"name": "Game", "guid": "", "startup_map": "m"},
        {"name": "Game", "startup_map": "m"},
    ],
)
def test_parse_invalid_project(tmp_path: Path, section: dict[str, str]) -> None:
    pdir = tmp_path / "Game"
    with pytest.raises(FeError):
        project.parse({"project": section}, pdir, pdir / "Game.fproject")


def test_sample_game_project_loads() -> None:
    root = Path(__file__).resolve().parents[3]
    proj = project.load(root, "SampleGame")
    assert proj.startup_map == "Maps/Boot"


def test_parser_accepts_documented_commands() -> None:
    parser = build_parser()
    args = parser.parse_args(["build", "--target", "standalone", "--config", "shipping"])
    assert (args.command, args.target, args.config) == ("build", "standalone", "shipping")
    args = parser.parse_args(["test", "smoke", "--mode", "packaged"])
    assert (args.suite, args.mode) == ("smoke", "packaged")


def test_editor_test_config_is_a_clean_error(capsys: pytest.CaptureFixture[str]) -> None:
    assert main(["build", "--target", "editor", "--config", "test"]) == 2
    assert "editor builds exist only in" in capsys.readouterr().err
