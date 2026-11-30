"""Driving `fe-cook` (incremental, parallel cooker; D-022/D-023)."""

import re
import sys
from dataclasses import dataclass
from pathlib import Path

from fetools import cargo, proc
from fetools.buildcfg import BuildSpec
from fetools.errors import FeError
from fetools.paths import exe_name, target_root
from fetools.project import Project

PLATFORM = "Win64"
_SUMMARY = re.compile(r"(\d+) cooked, (\d+) up to date, (\d+) removed")


@dataclass(frozen=True)
class CookResult:
    out_dir: Path
    cooked: list[str]
    removed: list[str]
    counts: tuple[int, int, int]
    """(cooked, up to date, removed)."""
    full_cook_reason: str | None
    output: str


def cooker_exe(root: Path) -> Path:
    return target_root(root) / "tools" / "release" / exe_name("fe-cook")


def build_cooker(root: Path) -> Path:
    """Builds `fe-cook` from the engine workspace (tool build, separate target dir)."""
    cmd = [
        "cargo",
        "build",
        "--manifest-path",
        str(root / "Cargo.toml"),
        "-p",
        "fe_cook",
        "--bin",
        "fe-cook",
        "--release",
        "--target-dir",
        str(target_root(root) / "tools"),
        *cargo.locked_flag(),
    ]
    code = proc.run(cmd)
    if code != 0:
        raise FeError(f"building fe-cook failed, exit code {code}")
    return cooker_exe(root)


def write_pak(
    root: Path, content: Path, out: Path, *, priority: int = 0, base: Path | None = None
) -> str:
    """`fe-cook pak`: the `.fpak` container of a cooked directory (a patch over `base` if
    given). Returns the cooker's summary line."""
    exe = build_cooker(root)
    cmd = [str(exe), "pak", "--content", str(content), "--out", str(out)]
    cmd += ["--priority", str(priority)]
    if base is not None:
        cmd += ["--base", str(base)]
    result = proc.capture(cmd)
    if result.returncode != 0:
        raise FeError(f"fe-cook pak failed:\n{result.stdout}{result.stderr}")
    return result.stdout.strip()


def cooked_dir(root: Path, project: Project, spec: BuildSpec) -> Path:
    return root / "Cooked" / project.name / f"{PLATFORM}-{spec.config.value}"


def parse_output(out_dir: Path, output: str) -> CookResult:
    cooked = [
        line[len("cooked: ") :] for line in output.splitlines() if line.startswith("cooked: ")
    ]
    removed = [
        line[len("removed: ") :] for line in output.splitlines() if line.startswith("removed: ")
    ]
    reason = next(
        (
            line[len("fe-cook: full cook (") : -1]
            for line in output.splitlines()
            if line.startswith("fe-cook: full cook (")
        ),
        None,
    )
    match = _SUMMARY.search(output)
    if match is None:
        raise FeError(f"unexpected fe-cook output:\n{output}")
    counts = (int(match[1]), int(match[2]), int(match[3]))
    return CookResult(out_dir, cooked, removed, counts, reason, output)


def cook(
    root: Path,
    project: Project,
    spec: BuildSpec,
    *,
    force: bool = False,
    jobs: int = 0,
    out_dir: Path | None = None,
) -> CookResult:
    """Incrementally cooks `project` for `spec`'s config and returns what happened."""
    exe = build_cooker(root)
    out = out_dir or cooked_dir(root, project, spec)
    cmd = [
        str(exe),
        "cook",
        "--project",
        str(project.dir),
        "--out",
        str(out),
        "--platform",
        PLATFORM,
        "--config",
        spec.config.value,
        "--jobs",
        str(jobs),
    ]
    if force:
        cmd.append("--force")
    result = proc.capture(cmd)
    print(result.stdout, end="", file=sys.stderr, flush=True)
    if result.returncode != 0:
        raise FeError(f"cook failed:\n{result.stderr.strip()}")
    return parse_output(out, result.stdout)


def check_format(root: Path, project: Project) -> int:
    """`fe-cook format --check`: intermediate files must be canonical (D-008)."""
    exe = build_cooker(root)
    return proc.run([str(exe), "format", "--project", str(project.dir), "--check"])


def registry(root: Path, project: Project, *, json_output: bool = False) -> int:
    """`fe-cook registry`: every asset with its GUID and references, and every problem."""
    exe = build_cooker(root)
    args = [str(exe), "registry", "--project", str(project.dir)]
    return proc.run([*args, "--json"] if json_output else args)
