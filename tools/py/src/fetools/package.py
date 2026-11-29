"""Staging of packaged builds (docs/features/build-targets.md)."""

import shutil
from pathlib import Path

from fetools.buildcfg import BuildSpec, Target
from fetools.errors import FeError
from fetools.project import Project

PLATFORM = "Win64"
CONTENT_MANIFEST = "manifest.toml"  # must match fe_game::PACKAGED_CONTENT_MANIFEST
CONTENT_FORMAT_VERSION = 0


def staged_dir(staged_root: Path, spec: BuildSpec, project: Project) -> Path:
    return staged_root / f"{PLATFORM}-{spec.config.value}" / project.name


def content_manifest(project: Project, spec: BuildSpec) -> str:
    return (
        "# Packaged content table of contents. Placeholder until .fpak containers (M3).\n"
        f"format_version = {CONTENT_FORMAT_VERSION}\n"
        f'project = "{project.name}"\n'
        f'project_guid = "{project.guid}"\n'
        f'config = "{spec.config.value}"\n'
        f'platform = "{PLATFORM}"\n'
        "assets = []\n"
    )


def stage(project: Project, spec: BuildSpec, exe: Path, staged_root: Path) -> Path:
    """Lays out a packaged build exactly like a shipped game and returns its directory."""
    if spec.target is not Target.STANDALONE:
        raise FeError("only standalone builds can be packaged")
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
    content.mkdir()
    (content / CONTENT_MANIFEST).write_text(content_manifest(project, spec), encoding="utf-8")
    return dest
