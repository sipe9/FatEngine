"""`fe ddc`: the derived data cache (asset-pipeline.md: DDC; D-023).

- `fe ddc warm` cooks every build configuration from scratch into throwaway directories, so
  every expensive derived artifact (textures, shaders) is in the DDC, including the shared
  tier when `FE_DDC_SHARED` is set (writes are enabled for the warm).
- `fe ddc serve` runs `fe-ddc serve`, the shared tier's HTTP server for a trusted network."""

import tempfile
from pathlib import Path

from fetools import cargo, cook, proc
from fetools.errors import FeError
from fetools.paths import exe_name, target_root
from fetools.project import Project

CONFIGS = ("development", "test", "shipping")


def warm(root: Path, project: Project) -> int:
    exe = cook.build_cooker(root)
    for config in CONFIGS:
        with tempfile.TemporaryDirectory(prefix="fe-ddc-warm-") as out:
            cmd = [str(exe), "cook", "--project", str(project.dir), "--out", out]
            cmd += ["--config", config, "--force"]
            result = proc.capture(cmd, env_extra={"FE_DDC_SHARED_WRITE": "1"})
            if result.returncode != 0:
                raise FeError(f"warming ({config}) failed:\n{result.stdout}{result.stderr}")
            lines = [ln for ln in result.stdout.splitlines() if ln.startswith("fe-cook")]
            print(f"{config}: " + " | ".join(lines))
    return 0


def server_exe(root: Path) -> Path:
    return target_root(root) / "tools" / "release" / exe_name("fe-ddc")


def serve(root: Path, args: list[str]) -> int:
    code = proc.run(
        [
            "cargo",
            "build",
            "--manifest-path",
            str(root / "Cargo.toml"),
            "-p",
            "fe_ddc",
            "--bin",
            "fe-ddc",
            "--release",
            "--target-dir",
            str(target_root(root) / "tools"),
            *cargo.locked_flag(),
        ]
    )
    if code != 0:
        raise FeError(f"building fe-ddc failed, exit code {code}")
    return proc.run([str(server_exe(root)), "serve", *args])
