"""Cargo invocations for game projects."""

import os
from pathlib import Path

from fetools import proc
from fetools.buildcfg import BuildSpec
from fetools.errors import FeError
from fetools.project import Project


def locked_flag() -> list[str]:
    """CI builds must use the committed lockfiles."""
    return ["--locked"] if os.environ.get("CI") else []


def build_command(spec: BuildSpec, project: Project, target_root: Path) -> list[str]:
    """One cargo invocation per build target. Packaged builds are never built together with
    editor crates, so Cargo feature unification cannot leak editor code into them."""
    return [
        "cargo",
        "build",
        "--manifest-path",
        str(project.manifest),
        "--profile",
        spec.profile,
        "--target-dir",
        str(spec.target_dir(target_root)),
        *spec.feature_args(),
        *locked_flag(),
    ]


def build_env(spec: BuildSpec) -> dict[str, str]:
    return {"FE_BUILD_CONFIG": spec.config.value}


def build(spec: BuildSpec, project: Project, target_root: Path) -> Path:
    """Builds the project executable and returns its path."""
    code = proc.run(build_command(spec, project, target_root), env_extra=build_env(spec))
    if code != 0:
        raise FeError(f"build failed ({spec.target.value}/{spec.config.value}), exit code {code}")
    exe = spec.exe_path(target_root, project.name)
    if not exe.is_file():
        raise FeError(f"build succeeded but executable not found: {exe}")
    return exe


def tree_command(spec: BuildSpec, project: Project) -> list[str]:
    """`cargo tree` listing every crate linked into the given build."""
    return [
        "cargo",
        "tree",
        "--manifest-path",
        str(project.manifest),
        "--edges",
        "normal,build",
        "--prefix",
        "none",
        "--format",
        "{p}",
        *spec.feature_args(),
        *locked_flag(),
    ]
