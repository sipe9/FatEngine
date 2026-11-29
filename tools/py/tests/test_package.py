import tomllib
from pathlib import Path

import pytest

from fetools import package
from fetools.buildcfg import BuildSpec, Config, Target
from fetools.errors import FeError
from fetools.project import Project


def _project(tmp_path: Path) -> Project:
    pdir = tmp_path / "projects" / "Game"
    (pdir / "Config").mkdir(parents=True)
    (pdir / "Config" / "Game.toml").write_text("[game]\ntick_rate_hz = 30\n", encoding="utf-8")
    return Project(name="Game", dir=pdir, guid="g-1", startup_map="Maps/Boot")


def test_stage_lays_out_a_shipped_game(tmp_path: Path) -> None:
    project = _project(tmp_path)
    exe = tmp_path / "Game.exe"
    exe.write_bytes(b"MZ")
    spec = BuildSpec(Target.STANDALONE, Config.TEST)

    dest = package.stage(project, spec, exe, tmp_path / "Staged")

    assert dest == tmp_path / "Staged" / "Win64-test" / "Game"
    assert (dest / "Game.exe").read_bytes() == b"MZ"
    assert (dest / "Config" / "Game.toml").is_file()
    manifest = tomllib.loads((dest / "Content" / package.CONTENT_MANIFEST).read_text("utf-8"))
    assert manifest["project"] == "Game"
    assert manifest["config"] == "test"
    assert manifest["format_version"] == package.CONTENT_FORMAT_VERSION


def test_restaging_replaces_previous_output(tmp_path: Path) -> None:
    project = _project(tmp_path)
    exe = tmp_path / "Game.exe"
    exe.write_bytes(b"MZ")
    spec = BuildSpec(Target.STANDALONE, Config.SHIPPING)
    dest = package.stage(project, spec, exe, tmp_path / "Staged")
    (dest / "stale.txt").write_text("x", encoding="utf-8")
    package.stage(project, spec, exe, tmp_path / "Staged")
    assert not (dest / "stale.txt").exists()


def test_editor_builds_cannot_be_packaged(tmp_path: Path) -> None:
    project = _project(tmp_path)
    exe = tmp_path / "Game.exe"
    exe.write_bytes(b"MZ")
    with pytest.raises(FeError):
        package.stage(project, BuildSpec(Target.EDITOR, Config.DEVELOPMENT), exe, tmp_path)
