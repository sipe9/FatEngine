"""Test suites run by `fe test` (docs/TESTING.md)."""

import sys
import tempfile
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path

from fetools import cargo, cook, firewall, package, proc, runner
from fetools.buildcfg import BuildSpec, Config, Target
from fetools.paths import staged_root, target_root
from fetools.project import Project
from fetools.report import Report

SMOKE_TICKS = 60
# Smoke runs use a real (hidden) window so the platform layer is exercised without popping up
# windows on developer desktops; one extra run per mode is headless.
WINDOW = ["--window", "hidden"]
HEADLESS = ["--headless"]
SHOT_WIDTH, SHOT_HEIGHT = 640, 360
SHOT_SIZE = ["--width", str(SHOT_WIDTH), "--height", str(SHOT_HEIGHT)]


def _shot_args(path: Path) -> list[str]:
    return ["--screenshot-on-exit", str(path)]


def _screenshot_problems(path: Path) -> list[str]:
    size = runner.png_size(path)
    if size is None:
        return [f"no valid screenshot at {path.name}"]
    if size != (SHOT_WIDTH, SHOT_HEIGHT):
        return [f"screenshot is {size[0]}x{size[1]}, expected {SHOT_WIDTH}x{SHOT_HEIGHT}"]
    return []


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
    editor_sig = packaged_sig = None
    if mode in (Mode.EDITOR_STANDALONE, Mode.ALL):
        editor_sig = _smoke_editor_standalone(ctx, report)
    if mode in (Mode.PACKAGED, Mode.ALL):
        packaged_sig = _smoke_packaged(ctx, report, Config.TEST)
        _smoke_packaged(ctx, report, Config.SHIPPING)
    if mode is Mode.ALL:
        # Parity: cook-on-the-fly and the packaged build must load identical content.
        problems: list[str] = []
        if editor_sig is None or packaged_sig is None:
            problems.append("a run mode did not report its startup map")
        elif editor_sig != packaged_sig:
            problems.append(f"editor-standalone: {editor_sig}")
            problems.append(f"packaged:          {packaged_sig}")
        report.add("smoke: parity: editor-standalone and packaged load the same map", problems)


def _smoke_editor_standalone(ctx: Context, report: Report) -> str | None:
    """Returns the 'map loaded' signature for the parity check."""
    spec = BuildSpec(Target.EDITOR, Config.DEVELOPMENT)
    exe = cargo.build(spec, ctx.project, ctx.target_root)
    with tempfile.TemporaryDirectory(prefix="fe-smoke-") as scratch:
        cwd = Path(scratch)
        shot = cwd / "editor-standalone.png"
        result = runner.run_game(
            exe, ["--frames", str(SMOKE_TICKS), *WINDOW, *SHOT_SIZE, *_shot_args(shot)], cwd=cwd
        )
        problems = runner.clean_exit_problems(result, ticks=SMOKE_TICKS, expect_logs=True)
        problems += _screenshot_problems(shot)
        if 'mode="editor-standalone"' not in result.output:
            problems.append("run mode is not editor-standalone")
        if "cook-on-the-fly linked" not in result.output:
            problems.append("cooker not linked in the editor build")
        signature = runner.map_signature(result.output)
        if signature is None:
            problems.append("startup map not loaded (no 'map loaded' line)")
        if 'surface="window"' not in result.output:
            problems.append("no native window was created")
        report.add(
            "smoke: editor-standalone opens a window, cooks on the fly and exits cleanly",
            problems,
        )

        missing = cwd / "NoSuchProject"
        result = runner.run_game(
            exe, ["--frames", "1", *HEADLESS, "--project", str(missing)], cwd=cwd
        )
        report.add(
            "smoke: editor-standalone fails cleanly on a missing project",
            runner.failure_problems(
                result, exit_code=runner.EXIT_DATA, needle="required directory missing"
            ),
        )
    return signature


def package_build(ctx: Context, config: Config) -> tuple[Path, str]:
    """Build + incremental cook + stage. Returns (staged dir, executable name)."""
    spec = BuildSpec(Target.STANDALONE, config)
    exe = cargo.build(spec, ctx.project, ctx.target_root)
    cooked = cook.cook(ctx.root, ctx.project, spec)
    return package.stage(ctx.project, spec, exe, cooked.out_dir, ctx.staged_root), exe.name


def _smoke_packaged(ctx: Context, report: Report, config: Config) -> str | None:
    """Returns the 'map loaded' signature (test config) for the parity check."""
    staged, exe_name = package_build(ctx, config)
    label = f"packaged/{config.value}"
    signature: str | None = None
    with tempfile.TemporaryDirectory(prefix="fe-smoke-") as scratch:
        # Run from a copy outside the repo: packaged builds must not depend on the source tree.
        copy = runner.isolated_copy(staged, Path(scratch))
        copy_exe = copy / exe_name
        expect_logs = config is not Config.SHIPPING
        result = runner.run_game(copy_exe, ["--frames", str(SMOKE_TICKS), *WINDOW], cwd=copy)
        problems = runner.clean_exit_problems(result, ticks=SMOKE_TICKS, expect_logs=expect_logs)
        if expect_logs:
            if 'mode="packaged"' not in result.output:
                problems.append("run mode is not packaged")
            signature = runner.map_signature(result.output)
            if signature is None:
                problems.append("startup map not loaded (no 'map loaded' line)")
            if 'surface="window"' not in result.output:
                problems.append("no native window was created")
        if "cook-on-the-fly" in result.output:
            problems.append("packaged build reports the cooker")
        report.add(f"smoke: {label} boots from an isolated copy and exits cleanly", problems)

        if config is Config.SHIPPING:
            shot = Path(scratch) / "shipping.png"
            result = runner.run_game(copy_exe, ["--frames", "1", *_shot_args(shot)], cwd=copy)
            problems = runner.failure_problems(
                result, exit_code=runner.EXIT_USAGE, needle="requires a build with automation"
            )
            if shot.exists():
                problems.append("shipping build wrote a screenshot")
            report.add(f"smoke: {label} has no automation (rejects --screenshot-on-exit)", problems)
            return signature

        shot = Path(scratch) / "packaged-headless.png"
        result = runner.run_game(
            copy_exe,
            ["--frames", str(SMOKE_TICKS), *HEADLESS, *SHOT_SIZE, *_shot_args(shot)],
            cwd=copy,
        )
        problems = runner.clean_exit_problems(result, ticks=SMOKE_TICKS, expect_logs=True)
        if 'surface="headless"' not in result.output:
            problems.append("headless run created a window")
        problems += _screenshot_problems(shot)
        report.add(f"smoke: {label} runs headless and captures a frame", problems)

        result = runner.run_game(
            copy_exe, ["--frames", "1", *HEADLESS, "--project", scratch], cwd=copy
        )
        report.add(
            f"smoke: {label} rejects --project",
            runner.failure_problems(result, exit_code=runner.EXIT_DATA, needle="not allowed"),
        )

        (copy / "Content" / package.CONTENT_MANIFEST).unlink()
        result = runner.run_game(copy_exe, ["--frames", "1", *HEADLESS], cwd=copy)
        report.add(
            f"smoke: {label} fails cleanly when content is missing",
            runner.failure_problems(
                result, exit_code=runner.EXIT_DATA, needle="packaged content missing"
            ),
        )
    return signature


def cook_suite(ctx: Context, report: Report) -> None:
    """Incremental cooking end to end on the real project (D-022); the detailed cases are Rust
    unit tests in tools/cook."""
    spec = BuildSpec(Target.STANDALONE, Config.TEST)
    with tempfile.TemporaryDirectory(prefix="fe-cook-") as scratch:
        out = Path(scratch) / "out"
        first = cook.cook(ctx.root, ctx.project, spec, force=True, out_dir=out)
        report.add(
            "cook: forced cook cooks every asset",
            [] if first.counts[0] > 0 and first.counts[1] == 0 else [f"counts {first.counts}"],
        )
        second = cook.cook(ctx.root, ctx.project, spec, out_dir=out)
        report.add(
            "cook: re-cook without changes cooks nothing",
            [] if second.counts[0] == 0 else [f"recooked {second.cooked}"],
        )
        serial = cook.cook(
            ctx.root, ctx.project, spec, force=True, jobs=1, out_dir=Path(scratch) / "serial"
        )
        same = runner.tree_bytes(serial.out_dir) == runner.tree_bytes(out)
        report.add(
            "cook: serial and parallel cooks are byte-identical",
            [] if same else ["outputs differ"],
        )
