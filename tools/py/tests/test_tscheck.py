import json
import shutil
from pathlib import Path

import pytest

from fetools import tscheck
from fetools.project import Project

ROOT = Path(__file__).resolve().parents[3]


def test_wrong_values_tsc_missed_are_reported() -> None:
    first, third = 4, 6
    output = f"bad.ts({first},5): error TS2353: ...\nbad.ts({third},14): error TS2322: ...\n"
    missed = tscheck.accepted_wrong_values(output)
    assert tscheck.WRONG_VALUES[0][0] not in missed
    assert tscheck.WRONG_VALUES[2][0] not in missed
    assert tscheck.WRONG_VALUES[1][0] in missed
    assert len(missed) == len(tscheck.WRONG_VALUES) - 2


def _fake_repo(tmp_path: Path) -> tuple[Path, Project]:
    """A copy of the real schema and a project holding one material, a non-asset JSON file,
    an import record (not a schema root) and a binary sidecar."""
    schema = tmp_path / "editor" / "schema"
    schema.mkdir(parents=True)
    for name in ("assets.d.ts", "assets.schema.json"):
        shutil.copyfile(ROOT / "editor" / "schema" / name, schema / name)
    content = tmp_path / "projects" / "Game" / "Content"
    content.mkdir(parents=True)
    (tmp_path / "engine" / "content").mkdir(parents=True)
    material = json.loads(
        next((ROOT / "projects" / "SampleGame" / "Content").rglob("*.fmat")).read_text("utf-8")
    )
    (content / "M.fmat").write_text(json.dumps(material), encoding="utf-8")
    (content / "R.fimport").write_text('{"format": "fe.import"}', encoding="utf-8")
    (content / "D.fmat.bulk").write_bytes(b"\xff\x00")
    project = Project(name="Game", dir=content.parent, guid="", startup_map="")
    return tmp_path, project


def test_assets_are_found_by_their_format(tmp_path: Path) -> None:
    root, project = _fake_repo(tmp_path)
    out = tmp_path / "out"
    out.mkdir()
    assert tscheck.write_checks(root, project, out) == 1
    check = (out / "assets_check.ts").read_text("utf-8")
    assert 'AssetFormats["fe.material"]' in check
    assert "fe.import" not in check


@pytest.mark.skipif(tscheck.tsc() is None, reason="tsc not installed")
def test_an_asset_that_does_not_fit_is_reported(tmp_path: Path) -> None:
    root, project = _fake_repo(tmp_path)
    assert tscheck.check(root, project) == []
    material = project.dir / "Content" / "M.fmat"
    value = json.loads(material.read_text("utf-8"))
    value["alpha_mode"] = "glass"
    material.write_text(json.dumps(value), encoding="utf-8")
    problems = tscheck.check(root, project)
    assert len(problems) == 1
    assert "do not type-check" in problems[0]


@pytest.mark.skipif(
    tscheck.tsc() is None or tscheck.node() is None, reason="tsc or node not installed"
)
def test_the_ui_checks_pass_and_a_type_error_is_reported(tmp_path: Path) -> None:
    assert tscheck.ui_check(ROOT) == []

    # A copy of the UI and its schema, with a type error in the client.
    # (Not the UI's build; node_modules too, for the packages' types.)
    def build(folder: str, _: list[str]) -> list[str]:
        return ["dist"] if Path(folder) == ROOT / tscheck.UI_DIR else []

    for rel in (tscheck.UI_DIR, tscheck.SCHEMA_DIR):
        shutil.copytree(ROOT / rel, tmp_path / rel, ignore=build)
    client = tmp_path / tscheck.UI_DIR / "src" / "ipc" / "client.ts"
    # Wrong for tsc, harmless when Node runs it (so the tests still pass).
    text = client.read_text("utf-8") + 'export const wrong: number = "x";\n'
    client.write_text(text, encoding="utf-8")
    problems = tscheck.ui_check(tmp_path)
    # Both TypeScript projects include the client (the browser code; its tests).
    assert len(problems) == 2
    assert all("does not type-check" in p and "client.ts" in p for p in problems)
