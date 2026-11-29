"""Test suites run by `fe test` (docs/TESTING.md)."""

import sys
import tempfile
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path

from fetools import cargo, firewall, package, proc, runner
from fetools.buildcfg import BuildSpec, Config, Target
from fetools.paths import staged_root, target_root
from fetools.project import Project
from fetools.report import Report

SMOKE_TICKS = 60


class Mode(StrEnum):
    EDITOR_STANDALONE = "editor-standalone"
    PACKAGED = "packaged"
    ALL = "all"


@dataclass(frozen=True)
class Context:
    root: Path
    project: Project

    @property
    def target_root(self) -> Path:
        return target_root(self.root)

    @property
    def staged_root(self) -> Path:
        return staged_root(self.root)


def unit(ctx: Context, report: Report) -> None:
    """Rust unit tests (engine with/without editor code paths, game project) and Python tests."""
    engine = ctx.root / "Cargo.toml"
    report.check(
        "rust: engine workspace (packaged code paths)",
        proc.run(["cargo", "test", "--workspace", "--manifest-path", str(engine)]),
    )
    report.check(
        "rust: engine workspace (all features, editor code paths)",
        proc.run(
            ["cargo", "test", "--workspace", "--all-features", "--manifest-path", str(engine)]
        ),
    )
    spec = BuildSpec(Target.EDITOR, Config.DEBUG)
    report.check(
        f"rust: {ctx.project.name}",
        proc.run(
            [
                "cargo",
                "test",
                "--manifest-path",
                str(ctx.project.manifest),
                "--target-dir",
                str(spec.target_dir(ctx.target_root)),
                *spec.feature_args(),
            ]
        ),
    )
    report.check(
        "python: fetools",
        proc.run([sys.executable, "-m", "pytest", str(ctx.root / "tools" / "py" / "tests")]),
    )


def firewall_suite(ctx: Context, report: Report) -> None:
    """No editor/tool crates in any packaged config; no automation crates in shipping."""
    for config in Config:
        spec = BuildSpec(Target.STANDALONE, config)
        result = proc.capture(cargo.tree_command(spec, ctx.project))
        if result.returncode != 0:
            report.add(f"firewall: packaged/{config.value}", [result.stderr.strip()])
            continue
        crates = firewall.parse_cargo_tree(result.stdout)
        found = firewall.violations(crates, spec)
        report.add(
            f"firewall: packaged/{config.value}",
            [f"forbidden crate linked: {c}" for c in found],
        )

    # Guard against a vacuous check: the editor build must contain the tool crate.
    editor = BuildSpec(Target.EDITOR, Config.DEVELOPMENT)
    result = proc.capture(cargo.tree_command(editor, ctx.project))
    crates = firewall.parse_cargo_tree(result.stdout)
    report.add(
        "firewall: editor build links fe_cook (check is not vacuous)",
        [] if "fe_cook" in crates else ["fe_cook missing from the editor build graph"],
    )


def smoke(ctx: Context, report: Report, mode: Mode) -> None:
    """Boot the game in each run mode and check clean exits and clean failures."""
    if mode in (Mode.EDITOR_STANDALONE, Mode.ALL):
        _smoke_editor_standalone(ctx, report)
    if mode in (Mode.PACKAGED, Mode.ALL):
        for config in (Config.TEST, Config.SHIPPING):
            _smoke_packaged(ctx, report, config)


def _smoke_editor_standalone(ctx: Context, report: Report) -> None:
    spec = BuildSpec(Target.EDITOR, Config.DEVELOPMENT)
    exe = cargo.build(spec, ctx.project, ctx.target_root)
    with tempfile.TemporaryDirectory(prefix="fe-smoke-") as scratch:
        cwd = Path(scratch)
        result = runner.run_game(exe, ["--frames", str(SMOKE_TICKS)], cwd=cwd)
        problems = runner.clean_exit_problems(result, ticks=SMOKE_TICKS, expect_logs=True)
        if 'mode="editor-standalone"' not in result.output:
            problems.append("run mode is not editor-standalone")
        if "cook-on-the-fly linked" not in result.output:
            problems.append("cooker not linked in the editor build")
        report.add("smoke: editor-standalone boots and exits cleanly", problems)

        missing = cwd / "NoSuchProject"
        result = runner.run_game(exe, ["--frames", "1", "--project", str(missing)], cwd=cwd)
        report.add(
            "smoke: editor-standalone fails cleanly on a missing project",
            runner.failure_problems(
                result, exit_code=runner.EXIT_DATA, needle="required directory missing"
            ),
        )


def _smoke_packaged(ctx: Context, report: Report, config: Config) -> None:
    spec = BuildSpec(Target.STANDALONE, config)
    exe = cargo.build(spec, ctx.project, ctx.target_root)
    staged = package.stage(ctx.project, spec, exe, ctx.staged_root)
    label = f"packaged/{config.value}"
    with tempfile.TemporaryDirectory(prefix="fe-smoke-") as scratch:
        # Run from a copy outside the repo: packaged builds must not depend on the source tree.
        copy = runner.isolated_copy(staged, Path(scratch))
        copy_exe = copy / exe.name
        expect_logs = config is not Config.SHIPPING
        result = runner.run_game(copy_exe, ["--frames", str(SMOKE_TICKS)], cwd=copy)
        problems = runner.clean_exit_problems(result, ticks=SMOKE_TICKS, expect_logs=expect_logs)
        if expect_logs and 'mode="packaged"' not in result.output:
            problems.append("run mode is not packaged")
        if "cook-on-the-fly" in result.output:
            problems.append("packaged build reports the cooker")
        report.add(f"smoke: {label} boots from an isolated copy and exits cleanly", problems)

        if config is Config.SHIPPING:
            return

        result = runner.run_game(copy_exe, ["--frames", "1", "--project", scratch], cwd=copy)
        report.add(
            f"smoke: {label} rejects --project",
            runner.failure_problems(result, exit_code=runner.EXIT_DATA, needle="not allowed"),
        )

        (copy / "Content" / package.CONTENT_MANIFEST).unlink()
        result = runner.run_game(copy_exe, ["--frames", "1"], cwd=copy)
        report.add(
            f"smoke: {label} fails cleanly when content is missing",
            runner.failure_problems(
                result, exit_code=runner.EXIT_DATA, needle="packaged content missing"
            ),
        )
