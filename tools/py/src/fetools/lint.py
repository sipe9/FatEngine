"""`fe lint`: static checks for Rust, Python and repository hygiene (docs/TESTING.md)."""

import os
import sys
from pathlib import Path

from fetools import cook, lfs, proc, shader, tscheck, validation
from fetools.buildcfg import BuildSpec, Config, Target
from fetools.paths import target_root
from fetools.project import Project
from fetools.report import Report


def lint(root: Path, project: Project, report: Report) -> None:
    engine = str(root / "Cargo.toml")
    game = str(project.manifest)
    tools_py = root / "tools" / "py"

    report.check(
        "rustfmt: engine", proc.run(["cargo", "fmt", "--all", "--check", "--manifest-path", engine])
    )
    report.check(
        "rustfmt: " + project.name, proc.run(["cargo", "fmt", "--check", "--manifest-path", game])
    )

    clippy_tail = ["--", "-D", "warnings"]
    report.check(
        "clippy: engine",
        proc.run(
            [
                "cargo",
                "clippy",
                "--workspace",
                "--all-targets",
                "--manifest-path",
                engine,
                *clippy_tail,
            ]
        ),
    )
    report.check(
        "clippy: engine (all features)",
        proc.run(
            [
                "cargo",
                "clippy",
                "--workspace",
                "--all-targets",
                "--all-features",
                "--manifest-path",
                engine,
                *clippy_tail,
            ]
        ),
    )
    for spec in (BuildSpec(Target.EDITOR, Config.DEBUG), BuildSpec(Target.STANDALONE, Config.TEST)):
        report.check(
            f"clippy: {project.name} ({spec.target.value})",
            proc.run(
                [
                    "cargo",
                    "clippy",
                    "--all-targets",
                    "--manifest-path",
                    game,
                    "--target-dir",
                    str(spec.target_dir(target_root(root))),
                    *spec.feature_args(),
                    *clippy_tail,
                ]
            ),
        )

    if proc.has_tool("cargo-deny"):
        report.check(
            "cargo-deny: engine", proc.run(["cargo", "deny", "--manifest-path", engine, "check"])
        )
    elif os.environ.get("CI"):
        report.add("cargo-deny: engine", ["cargo-deny is required in CI but not installed"])
    else:
        print("[skip] cargo-deny not installed (required in CI)", flush=True)

    py = sys.executable
    report.check("ruff: check", proc.run([py, "-m", "ruff", "check", str(tools_py)]))
    report.check("ruff: format", proc.run([py, "-m", "ruff", "format", "--check", str(tools_py)]))
    report.check("pyright", proc.run([py, "-m", "pyright", "--project", str(tools_py)]))

    report.check(
        f"intermediate format: {project.name} files are canonical (D-008)",
        cook.check_format(root, project),
    )
    report.check(
        f"asset registry: {project.name} has no duplicate GUIDs, dangling references or bad "
        "bulk sidecars",
        cook.registry(root, project),
    )
    report.check(
        f"content validation: {project.name} passes the built-in and project rules",
        validation.main(root, project),
    )
    report.check(
        "GPU types header is up to date (fe-shader gen-types --check)",
        shader.gen_types_check(root),
    )
    ts_check = "editor schema: TypeScript compiles and every asset type-checks (D-029)"
    ui_check = "editor UI: the React app and the IPC client type-check, their tests pass (D-007)"
    if tscheck.tsc() is not None:
        report.add(ts_check, tscheck.check(root, project))
    elif os.environ.get("CI"):
        report.add(ts_check, ["tsc is required in CI but not installed"])
    else:
        print("[skip] tsc not installed (npm install -g typescript; required in CI)", flush=True)
    if tscheck.tsc() is not None and tscheck.node() is not None:
        report.add(ui_check, tscheck.ui_check(root))
    elif os.environ.get("CI"):
        report.add(ui_check, ["tsc and node are required in CI"])
    else:
        print("[skip] editor UI check: needs tsc and node (required in CI)", flush=True)
    report.add("git-lfs hygiene", lfs.check(root))
