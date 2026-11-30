"""Staging of packaged builds (docs/features/build-targets.md).

Packaged content is one `.fpak` container (`fe-cook pak`, M3.6) written by a `packer`; without
one, the manifest and loose cooked files are copied instead (unit tests, debugging)."""

import shutil
import tomllib
from collections.abc import Callable
from pathlib import Path
from typing import Any, cast

from fetools.buildcfg import BuildSpec, Target
from fetools.errors import FeError
from fetools.project import Project

PLATFORM = "Win64"
CONTENT_MANIFEST = "manifest.toml"  # must match fe_asset::manifest::FILE_NAME
PAK_EXTENSION = ".fpak"  # must match fe_io::pak::EXTENSION

# Writes the container of a cooked directory (first argument) to a file (second argument).
Packer = Callable[[Path, Path], None]


def staged_dir(staged_root: Path, spec: BuildSpec, project: Project) -> Path:
    return staged_root / f"{PLATFORM}-{spec.config.value}" / project.name


def pak_name(project: Project) -> str:
    return f"{project.name}{PAK_EXTENSION}"


def stage(  # noqa: PLR0917 - positional like every caller
    project: Project,
    spec: BuildSpec,
    exe: Path,
    cooked: Path,
    staged_root: Path,
    packer: Packer | None = None,
) -> Path:
    """Lays out a packaged build exactly like a shipped game and returns its directory: the
    executable, the project config and the content (`Content/<Project>.fpak` from `packer`, or
    the manifest and loose cooked files without one)."""
    if spec.target is not Target.STANDALONE:
        raise FeError("only standalone builds can be packaged")
    if not (cooked / CONTENT_MANIFEST).is_file():
        raise FeError(f"no cooked content at {cooked} (run `fe cook`)")
    dest = staged_dir(staged_root, spec, project)
    if dest.exists():
        shutil.rmtree(dest)
    dest.mkdir(parents=True)

    shutil.copy2(exe, dest / exe.name)

    config_src = project.dir / "Config"
    if config_src.is_dir():
        shutil.copytree(config_src, dest / "Config")
    else:
        (dest / "Config").mkdir()

    content = dest / "Content"
    if packer is not None:
        content.mkdir()
        packer(cooked, content / pak_name(project))
        return dest
    for rel in content_files(cooked):
        target = content / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(cooked / rel, target)
    return dest


def content_files(cooked: Path) -> list[str]:
    """The manifest and every file it lists: exactly what a packaged build may read. Anything
    else in the cooked directory (the cooker's output ledger, stray files) is not staged."""
    data = tomllib.loads((cooked / CONTENT_MANIFEST).read_text(encoding="utf-8"))
    assets = cast("list[dict[str, Any]]", data.get("assets", []))
    files = [CONTENT_MANIFEST]
    for asset in assets:
        rel = str(asset["file"])
        if rel.startswith(("/", "\\")) or ".." in rel.split("/"):
            raise FeError(f"manifest entry '{rel}' escapes the cooked directory")
        if not (cooked / rel).is_file():
            raise FeError(f"cooked file missing: {cooked / rel} (run `fe cook`)")
        files.append(rel)
    return files
