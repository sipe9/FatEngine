"""The generated editor schema under TypeScript (D-029): `editor/schema/assets.d.ts` compiles
under `tsc --strict`, every intermediate asset of the project and the engine content
type-checks against its format's type (`AssetFormats["fe.map"]`, ...), and a set of wrong
values each fails to compile, so the check is not vacuous.

The Rust side keeps the file up to date (`cargo test -p fe_cook --test reflect`); this proves
the TypeScript the editor UI will import accepts exactly the data the cooker does.

`ui_check` does the same for the UI's own code (`editor/ui`, React): it compiles against the
generated messages (`editor/schema/ipc.d.ts`) and its npm packages' types, and its tests pass
under Node, which runs TypeScript by stripping the types (Node 22.18 or later)."""

import json
import re
import shutil
import tempfile
from pathlib import Path
from typing import cast

from fetools import editor_app, proc
from fetools.errors import FeError
from fetools.project import Project

SCHEMA_DIR = Path("editor") / "schema"
UI_DIR = Path("editor") / "ui"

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


def node() -> Path | None:
    found = shutil.which("node")
    return Path(found) if found else None


def ui_check(root: Path) -> list[str]:
    """Problems with the UI's code, if any: its two TypeScript projects (the browser code;
    what runs under Node) and its Node tests. Installs its npm packages first if needed."""
    compiler, runtime = tsc(), node()
    if compiler is None or runtime is None:
        return ["tsc and node are needed (npm install -g typescript)"]
    ui = root / UI_DIR
    try:
        editor_app.ensure_ui_packages(root)
    except FeError as e:
        return [str(e)]
    problems: list[str] = []
    for config in ("tsconfig.json", "tsconfig.node.json"):
        result = proc.capture([str(compiler), "-p", str(ui / config)], cwd=root)
        if result.returncode != 0:
            output = result.stdout.strip()
            problems.append(f"editor/ui ({config}) does not type-check:\n{output}")
    # A test that awaits forever fails after 20 s; the whole run gives up after 120 s.
    tests = [str(runtime), "--test", "--test-timeout=20000", "src/**/*.test.ts"]
    try:
        result = proc.capture(tests, cwd=ui, timeout=120)
    except FeError as e:
        return [*problems, f"editor/ui tests: {e}"]
    if result.returncode != 0:
        output = (result.stdout + result.stderr).strip().splitlines()
        problems.append("editor/ui tests fail:\n" + "\n".join(output[-40:]))
    return problems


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
