"""Staging of packaged builds (docs/features/build-targets.md)."""

import shutil
from pathlib import Path

from fetools.buildcfg import BuildSpec, Target
from fetools.errors import FeError
from fetools.project import Project

PLATFORM = "Win64"
CONTENT_MANIFEST = "manifest.toml"  # must match fe_asset::manifest::FILE_NAME


def staged_dir(staged_root: Path, spec: BuildSpec, project: Project) -> Path:
    return staged_root / f"{PLATFORM}-{spec.config.value}" / project.name


def stage(project: Project, spec: BuildSpec, exe: Path, cooked: Path, staged_root: Path) -> Path:
    """Lays out a packaged build exactly like a shipped game and returns its directory:
    the executable, the project config and the cooked content (with its manifest)."""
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

    shutil.copytree(cooked, dest / "Content")
    return dest
