"""`fe import`: importing source files (OBJ + MTL, glTF 2.0, FBX, USD, PNG/JPEG/TGA) into a
project's content through `fe-import` (asset-pipeline.md: import)."""

import sys
from pathlib import Path

from fetools import cargo, proc, project
from fetools.errors import FeError
from fetools.paths import exe_name, target_root

USAGE = """\
fe import SOURCE --as NAME [options]   import (or reimport) SOURCE as Content/NAME
fe import reimport [NAME...] [--force] reimport records whose source files changed
fe import list                         list import records
Options are passed to fe-import; `fe import help` lists them. --project NAME picks the
game project (default: SampleGame)."""

_COMMANDS = ("reimport", "list")


def importer_exe(root: Path) -> Path:
    return target_root(root) / "tools" / "release" / exe_name("fe-import")


def build_importer(root: Path) -> Path:
    """Builds `fe-import` from the engine workspace (tool build, shared target dir)."""
    cmd = [
        "cargo",
        "build",
        "--manifest-path",
        str(root / "Cargo.toml"),
        "-p",
        "fe_import",
        "--bin",
        "fe-import",
        "--release",
        "--target-dir",
        str(target_root(root) / "tools"),
        *cargo.locked_flag(),
    ]
    code = proc.run(cmd)
    if code != 0:
        raise FeError(f"building fe-import failed, exit code {code}")
    return importer_exe(root)


def run(root: Path, args: list[str], default_project: str) -> int:
    """Runs `fe-import` for the project named by `--project` (anywhere in `args`)."""
    rest = list(args)
    name = default_project
    if "--project" in rest:
        i = rest.index("--project")
        if i + 1 >= len(rest):
            raise FeError("--project needs a project name")
        name = rest[i + 1]
        del rest[i : i + 2]
    if not rest:
        raise FeError(f"nothing to import\n{USAGE}")
    if rest[0] == "help":
        return proc.run([str(build_importer(root)), "--help"])
    command = "import"
    if rest[0] in _COMMANDS:
        command, rest = rest[0], rest[1:]
    proj = project.load(root, name)
    exe = build_importer(root)
    # USD sources are converted by fetools.usd_export, run with this Python (usd-core).
    return proc.run(
        [str(exe), command, "--project", str(proj.dir), *rest],
        env_extra={"FE_USD_PYTHON": sys.executable},
    )
