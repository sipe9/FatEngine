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


def _cooked(tmp_path: Path) -> Path:
    cooked = tmp_path / "Cooked" / "Game" / "Win64-test"
    (cooked / "Maps").mkdir(parents=True)
    (cooked / package.CONTENT_MANIFEST).write_text(
        'format_version = 1\n[[assets]]\nguid = "00000000-0000-0000-0000-000000000002"\n'
        'kind = "map"\nname = "Maps/Boot"\nfile = "Maps/Boot.cmap"\n',
        encoding="utf-8",
    )
    (cooked / "Maps" / "Boot.cmap").write_bytes(b"FEMAP")
    return cooked


def _exe(tmp_path: Path) -> Path:
    exe = tmp_path / "Game.exe"
    exe.write_bytes(b"MZ")
    return exe


def test_stage_lays_out_a_shipped_game(tmp_path: Path) -> None:
    spec = BuildSpec(Target.STANDALONE, Config.TEST)
    dest = package.stage(
        _project(tmp_path), spec, _exe(tmp_path), _cooked(tmp_path), tmp_path / "Staged"
    )

    assert dest == tmp_path / "Staged" / "Win64-test" / "Game"
    assert (dest / "Game.exe").read_bytes() == b"MZ"
    assert (dest / "Config" / "Game.toml").is_file()
    assert (dest / "Content" / package.CONTENT_MANIFEST).is_file()
    assert (dest / "Content" / "Maps" / "Boot.cmap").read_bytes() == b"FEMAP"


def test_staging_skips_files_the_manifest_does_not_list(tmp_path: Path) -> None:
    cooked = _cooked(tmp_path)
    (cooked / ".fecook").write_text("{}", encoding="utf-8")
    (cooked / "stray.txt").write_text("x", encoding="utf-8")
    spec = BuildSpec(Target.STANDALONE, Config.TEST)
    dest = package.stage(_project(tmp_path), spec, _exe(tmp_path), cooked, tmp_path / "Staged")
    content = dest / "Content"
    staged = sorted(p.relative_to(content).as_posix() for p in content.rglob("*") if p.is_file())
    assert staged == ["Maps/Boot.cmap", package.CONTENT_MANIFEST]


def test_restaging_replaces_previous_output(tmp_path: Path) -> None:
    spec = BuildSpec(Target.STANDALONE, Config.SHIPPING)
    args = (_project(tmp_path), spec, _exe(tmp_path), _cooked(tmp_path), tmp_path / "Staged")
    dest = package.stage(*args)
    (dest / "stale.txt").write_text("x", encoding="utf-8")
    package.stage(*args)
    assert not (dest / "stale.txt").exists()


def test_staging_requires_cooked_content(tmp_path: Path) -> None:
    spec = BuildSpec(Target.STANDALONE, Config.TEST)
    with pytest.raises(FeError, match="no cooked content"):
        package.stage(_project(tmp_path), spec, _exe(tmp_path), tmp_path / "nothing", tmp_path)


def test_editor_builds_cannot_be_packaged(tmp_path: Path) -> None:
    spec = BuildSpec(Target.EDITOR, Config.DEVELOPMENT)
    with pytest.raises(FeError):
        package.stage(_project(tmp_path), spec, _exe(tmp_path), _cooked(tmp_path), tmp_path)


def test_a_packer_writes_the_content_as_one_container(tmp_path: Path) -> None:
    calls: list[tuple[Path, Path]] = []

    def packer(content: Path, out: Path) -> None:
        calls.append((content, out))
        out.write_bytes(b"FEPAK")

    spec = BuildSpec(Target.STANDALONE, Config.TEST)
    cooked = _cooked(tmp_path)
    dest = package.stage(
        _project(tmp_path), spec, _exe(tmp_path), cooked, tmp_path / "Staged", packer
    )
    content = dest / "Content"
    assert calls == [(cooked, content / "Game.fpak")]
    assert sorted(p.name for p in content.iterdir()) == ["Game.fpak"], "no loose files"
