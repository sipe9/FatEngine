"""The generated editor schema under TypeScript (D-029): `editor/schema/assets.d.ts` compiles
under `tsc --strict`, every intermediate asset of the project and the engine content
type-checks against its format's type (`AssetFormats["fe.map"]`, ...), and a set of wrong
values each fails to compile, so the check is not vacuous.

The Rust side keeps the file up to date (`cargo test -p fe_cook --test reflect`); this proves
the TypeScript the editor UI will import accepts exactly the data the cooker does."""

import json
import re
import shutil
import tempfile
from pathlib import Path
from typing import cast

from fetools import proc
from fetools.project import Project

SCHEMA_DIR = Path("editor") / "schema"

# Values the types must reject, one per line of `bad.ts`, each after `base: Map`.
WRONG_VALUES: tuple[tuple[str, str], ...] = (
    ("an unknown map field", "export const a: Map = { ...base, brightness: 1 };"),
    ("a string in clear_color", 'export const b: Map["settings"]["clear_color"] = ["red", 0, 0];'),
    ("clear_color of two elements", 'export const c: Map["settings"]["clear_color"] = [0, 0];'),
    ("an unknown alpha mode", 'export const d: Formats["fe.material"]["alpha_mode"] = "glass";'),
    (
        "a scene without nodes",
        'export const e: Formats["fe.scene"] = '
        '{ format: "fe.scene", schema_version: 1, guid: "x", name: "x" };',
    ),
    (
        "a texture slot that is not one",
        'export const f: Formats["fe.material"]["textures"] = { glow: { texture: "x", uv: 0 } };',
    ),
)

_ERROR_LINE = re.compile(r"^bad\.ts\((\d+),\d+\): error", re.MULTILINE)


def tsc() -> Path | None:
    found = shutil.which("tsc")
    return Path(found) if found else None


def assets(root: Path, project: Project, formats: set[str]) -> list[tuple[Path, dict[str, object]]]:
    """Every intermediate asset (a JSON file whose `format` is a schema root), sorted."""
    out: list[tuple[Path, dict[str, object]]] = []
    for content in (project.dir / "Content", root / "engine" / "content"):
        for path in sorted(content.rglob("*.f*")):
            if not path.is_file():
                continue
            try:
                value: object = json.loads(path.read_text(encoding="utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError):
                continue
            if not isinstance(value, dict):
                continue
            record = cast(dict[str, object], value)
            if record.get("format") in formats:
                out.append((path, record))
    return out


def write_checks(root: Path, project: Project, out: Path) -> int:
    """Writes `assets.d.ts`, `assets_check.ts` (every asset typed) and `bad.ts` (the wrong
    values) into `out`; returns the number of assets."""
    schema = root / SCHEMA_DIR
    shutil.copyfile(schema / "assets.d.ts", out / "assets.d.ts")
    roots: dict[str, str] = json.loads((schema / "assets.schema.json").read_text("utf-8"))["roots"]
    found = assets(root, project, set(roots))
    lines = ['import type { AssetFormats } from "./assets";', ""]
    for i, (path, value) in enumerate(found):
        lines.append(f"// {path.relative_to(root).as_posix()}")
        fmt = json.dumps(value["format"])
        lines.append(f"export const a{i}: AssetFormats[{fmt}] = {json.dumps(value)};")
    (out / "assets_check.ts").write_text("\n".join(lines) + "\n", encoding="utf-8")
    header = [
        'import type { AssetFormats as Formats } from "./assets";',
        'type Map = Formats["fe.map"];',
        "declare const base: Map;",
    ]
    bad = header + [line for _, line in WRONG_VALUES]
    (out / "bad.ts").write_text("\n".join(bad) + "\n", encoding="utf-8")
    return len(found)


def accepted_wrong_values(tsc_output: str) -> list[str]:
    """The wrong values `tsc` did not report (each sits on its own line of `bad.ts`)."""
    errors = {int(n) for n in _ERROR_LINE.findall(tsc_output)}
    first = 4  # after the three header lines
    return [what for i, (what, _) in enumerate(WRONG_VALUES) if first + i not in errors]


def check(root: Path, project: Project) -> list[str]:
    """Problems, if any (empty: the schema compiles, the assets fit, the wrong values fail)."""
    compiler = tsc()
    if compiler is None:
        return ["tsc not found (npm install -g typescript)"]
    flags = ["--noEmit", "--strict", "--target", "es2022", "--module", "esnext"]
    flags += ["--moduleResolution", "bundler"]
    problems: list[str] = []
    with tempfile.TemporaryDirectory(prefix="fe-tscheck-") as tmp:
        out = Path(tmp)
        count = write_checks(root, project, out)
        if count == 0:
            problems.append("no intermediate assets found")
        result = proc.capture([str(compiler), *flags, "assets_check.ts"], cwd=out)
        if result.returncode != 0:
            problems.append("the assets do not type-check:\n" + result.stdout.strip())
        result = proc.capture([str(compiler), *flags, "bad.ts"], cwd=out)
        problems += [f"tsc accepts {what}" for what in accepted_wrong_values(result.stdout)]
    return problems
