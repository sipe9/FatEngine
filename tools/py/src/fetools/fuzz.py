"""`fe fuzz`: longer fuzz runs with `fe-fuzz` (tools/fuzz). `fe ci` already fuzzes every target
briefly through `cargo test -p fe_fuzz`."""

from pathlib import Path

from fetools import cargo, proc
from fetools.errors import FeError
from fetools.paths import exe_name, target_root


def run(root: Path, args: list[str]) -> int:
    code = proc.run(
        [
            "cargo",
            "build",
            "--manifest-path",
            str(root / "Cargo.toml"),
            "-p",
            "fe_fuzz",
            "--bin",
            "fe-fuzz",
            "--release",
            "--target-dir",
            str(target_root(root) / "tools"),
            *cargo.locked_flag(),
        ]
    )
    if code != 0:
        raise FeError(f"building fe-fuzz failed, exit code {code}")
    exe = target_root(root) / "tools" / "release" / exe_name("fe-fuzz")
    return proc.run([str(exe), *(args or ["run", "all"])])
