"""The `fe` command line (docs/features/python-tooling.md)."""

import argparse
import io
import os
import sys
from collections.abc import Callable, Sequence
from pathlib import Path

from fetools import (
    cargo,
    cook,
    ddc,
    doctor,
    dstorage,
    editor_app,
    fuzz,
    gpu,
    importer,
    lint,
    perf,
    proc,
    project,
    shader,
    suites,
    validation,
)
from fetools.buildcfg import BuildSpec, Config, Target, parse_config, parse_target
from fetools.errors import FeError
from fetools.paths import repo_root, target_root
from fetools.report import Report

DEFAULT_PROJECT = "SampleGame"


def _add_project(p: argparse.ArgumentParser) -> None:
    p.add_argument("--project", default=DEFAULT_PROJECT, help="game project under projects/")


def _add_run_parsers(add_parser: Callable[..., argparse.ArgumentParser]) -> None:
    """`fe build`, `fe run` and `fe editor`."""
    _add_build_args(add_parser("build", help="build a game project"))

    run = add_parser("run", help="build and run (standalone targets run from the staged build)")
    _add_build_args(run)
    run.add_argument(
        "game_args", nargs=argparse.REMAINDER, help="arguments after -- go to the game"
    )

    editor_p = add_parser(
        "editor",
        help="build and run the editor (fe-editor): its web UI (npm + Vite) and the app",
    )
    _add_project(editor_p)
    editor_p.add_argument(
        "editor_args",
        nargs=argparse.REMAINDER,
        help="arguments after -- go to fe-editor (--ui-url http://localhost:5173: the UI from "
        "`npm run dev` in editor/ui, with hot reload)",
    )


def _add_build_args(p: argparse.ArgumentParser, default_target: str = "editor") -> None:
    p.add_argument("--target", default=default_target, choices=[t.value for t in Target])
    p.add_argument("--config", default="development", choices=[c.value for c in Config])
    _add_profiling(p)
    _add_project(p)


def _add_profiling(p: argparse.ArgumentParser) -> None:
    p.add_argument(
        "--profiling",
        action="store_true",
        help="build with Tracy profiling zones (connect a Tracy 0.15 viewer)",
    )


def _add_content_parsers(add_parser: Callable[..., argparse.ArgumentParser]) -> None:
    """`fe cook` and `fe assets`."""
    cook_p = add_parser("cook", help="incrementally cook project content (parallel)")
    cook_p.add_argument("--config", default="test", choices=[c.value for c in Config])
    cook_p.add_argument("--force", action="store_true", help="ignore the cook database")
    cook_p.add_argument("--jobs", type=int, default=0, help="worker threads (0 = per core)")
    _add_project(cook_p)

    assets_p = add_parser(
        "assets", help="the asset registry: GUIDs, kinds, references and problems"
    )
    assets_p.add_argument("--json", action="store_true", help="machine-readable output")
    _add_project(assets_p)

    import_p = add_parser(
        "import",
        help="import OBJ/glTF/FBX/USD/images into Content: fe import SOURCE --as NAME",
        description=importer.USAGE,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    import_p.add_argument("import_args", nargs=argparse.REMAINDER, help="fe-import arguments")

    fuzz_p = add_parser("fuzz", help="fuzz readers and importers: fe fuzz run [target] --seconds N")
    fuzz_p.add_argument("fuzz_args", nargs=argparse.REMAINDER, help="fe-fuzz arguments")

    validate_p = add_parser("validate", help="content validation: built-in and project rules")
    _add_project(validate_p)

    ddc_p = add_parser("ddc", help="derived data cache: warm (cook every config) or serve")
    ddc_p.add_argument("action", choices=["warm", "serve"])
    ddc_p.add_argument("ddc_args", nargs=argparse.REMAINDER, help="serve: fe-ddc arguments")
    _add_project(ddc_p)


def _add_gi_reference_parser(add_parser: Callable[..., argparse.ArgumentParser]) -> None:
    gi_ref = add_parser(
        "gi-reference", help="GI exit demos against the reference path tracer (M7.9, GPU)"
    )
    gi_ref_sub = gi_ref.add_subparsers(dest="gi_reference_command", required=True)
    gi_ref_run = gi_ref_sub.add_parser(
        "run", help="package, render each demo with GI and the reference, compare"
    )
    _add_project(gi_ref_run)
    gi_ref_run.add_argument("--demo", help="only this demo (a name in reference.toml)")
    gi_ref_run.add_argument(
        "--gi-mode",
        choices=["probes", "cache", "screen"],
        default="screen",
        help="v1's probes, the world radiance cache (GI v2 step 1) or screen probes on it (step"
        " 2, the game's default and this one's)",
    )


def _add_gi_stability_parser(add_parser: Callable[..., argparse.ArgumentParser]) -> None:
    gi_stab = add_parser(
        "gi-stability",
        help="GI's temporal instability along fixed camera paths, GI on and off (GPU)",
    )
    gi_stab_sub = gi_stab.add_subparsers(dest="gi_stability_command", required=True)
    gi_stab_run = gi_stab_sub.add_parser(
        "run", help="package, run each camera path with GI on and off, compare"
    )
    _add_project(gi_stab_run)
    gi_stab_run.add_argument("--only", help="only this demo or demo/path (names in stability.toml)")
    gi_stab_run.add_argument(
        "--gi-mode",
        choices=["probes", "cache", "screen"],
        default="screen",
        help="v1's probes, the world radiance cache (GI v2 step 1) or screen probes on it (step"
        " 2, the game's default and this one's)",
    )
    gi_stab_video = gi_stab_sub.add_parser(
        "video", help="package, render one path in two or three GI modes, MP4 side by side"
    )
    _add_project(gi_stab_video)
    gi_stab_video.add_argument("path", help="demo/path (names in stability.toml)")
    gi_stab_video.add_argument(
        "--modes",
        default="probes,screen",
        help="GI modes from the left, comma-separated: probes, cache, screen (default"
        " probes,screen)",
    )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="fe", description="FatEngine developer CLI")
    sub = parser.add_subparsers(dest="command", required=True)

    sub.add_parser("doctor", help="check toolchains and SDKs")
    sub.add_parser("setup", help="one-time setup: LFS hooks, pinned Rust, Python env")
    perf_p = sub.add_parser("perf", help="performance runs and comparisons (TESTING.md gate)")
    perf_sub = perf_p.add_subparsers(dest="perf_command", required=True)
    perf_run = perf_sub.add_parser("run", help="package, run N times, write perf/results/*.json")
    _add_project(perf_run)
    perf_run.add_argument("--runs", type=int, default=3)
    perf_run.add_argument("--frames", type=int, default=720)
    perf_run.add_argument(
        "--stretch", action="store_true", help="also run Maps/Instances1M (a data point, not gated)"
    )
    perf_run.add_argument(
        "--startup-only", action="store_true", help="only the startup map (no gate scenes)"
    )
    perf_compare = perf_sub.add_parser(
        "compare", help="compare two results (default: the two newest)"
    )
    perf_compare.add_argument("files", nargs="*", type=Path)
    _add_gi_reference_parser(sub.add_parser)
    _add_gi_stability_parser(sub.add_parser)
    shader_p = sub.add_parser(
        "shader", help="shader tools: gen-types [--check], compile <path> --entry --stage"
    )
    shader_p.add_argument("shader_args", nargs=argparse.REMAINDER, help="fe-shader arguments")
    gpu_p = sub.add_parser(
        "gpu", help="GPU adapters, capabilities and the D-003 hardware baseline verdict"
    )
    gpu_p.add_argument(
        "gpu_args",
        nargs=argparse.REMAINDER,
        help="arguments after -- go to fe-gpu (--json, --gpu <adapter>, --gpu-debug <level>)",
    )

    _add_run_parsers(sub.add_parser)
    _add_content_parsers(sub.add_parser)

    pkg = sub.add_parser("package", help="build, cook and stage a packaged build")
    pkg.add_argument("--config", default="test", choices=[c.value for c in Config])
    pkg.add_argument(
        "--loose", action="store_true", help="stage loose cooked files instead of an .fpak"
    )
    _add_profiling(pkg)
    _add_project(pkg)

    test = sub.add_parser("test", help="run test suites")
    test.add_argument(
        "suite",
        nargs="?",
        default="all",
        choices=["unit", "firewall", "cook", "smoke", "golden", "broker", "replay", "all"],
    )
    test.add_argument("--mode", default="all", choices=[m.value for m in suites.Mode])
    test.add_argument(
        "--file",
        action="append",
        type=Path,
        help="replay suite: replay these .fereplay files (default: record + committed replays)",
    )
    test.add_argument(
        "--update",
        action="store_true",
        help="replay suite: re-record committed replays (after intentional simulation changes)",
    )
    _add_project(test)

    dash_p = sub.add_parser(
        "dashboard", help="export engine status data for the status dashboard (test-results)"
    )
    dash_p.add_argument(
        "--render", action="store_true", help="also render showcase frames on the local GPU"
    )
    _add_project(dash_p)

    launcher_p = sub.add_parser(
        "launcher",
        help="a window to launch maps with feature toggles and debug views, and to run tests",
    )
    _add_project(launcher_p)

    golden_p = sub.add_parser(
        "golden", help="golden image tests: run (compare + HTML report) or update references"
    )
    golden_p.add_argument("action", choices=["run", "update"])
    golden_p.add_argument("--test", help="only this golden test")
    _add_project(golden_p)

    lint_p = sub.add_parser(
        "lint", help="formatting, clippy, ruff, pyright, cargo-deny, LFS hygiene"
    )
    _add_project(lint_p)

    ci = sub.add_parser(
        "ci",
        help="everything CI runs: lint + all tests (the milestone sweep; --quick between commits)",
    )
    ci.add_argument(
        "--quick",
        action="store_true",
        help="lint, unit tests (GPU tests included), firewall, cook and editor-standalone smoke "
        "tests: no packaged builds, goldens, broker or replays",
    )
    _add_project(ci)

    mcp_p = sub.add_parser(
        "mcp", help="run the fe-mcp broker (stdio MCP server for agents; see .mcp.json)"
    )
    _add_project(mcp_p)
    return parser


def _spec(args: argparse.Namespace) -> BuildSpec:
    return BuildSpec(parse_target(args.target), parse_config(args.config), args.profiling)


def _game_args(raw: list[str]) -> list[str]:
    return raw[1:] if raw[:1] == ["--"] else raw


# `fe ci --quick`: what catches most regressions in a few minutes. The packaged builds, golden
# images, the broker and replays run in the full sweep (`fe ci`, before milestone tags).
QUICK_SUITES = ("unit", "firewall", "cook", "smoke")


def _ci(root: Path, args: argparse.Namespace) -> int:
    """`fe ci`: the full sweep, or `--quick` between commits."""
    report = Report()
    lint.lint(root, project.load(root, args.project), report)
    if args.quick:
        args.mode = suites.Mode.EDITOR_STANDALONE.value
        for suite in QUICK_SUITES:
            args.suite = suite
            _test(root, args, report)
        return report.finish("fe ci --quick")
    args.suite, args.mode = "all", "all"
    _test(root, args, report)
    from fetools import dashboard  # noqa: PLC0415

    # The status dashboard shows the full sweep only.
    report.save(root / "test-results" / "fe-ci.json", dashboard.commit_of(root))
    return report.finish("fe ci")


def _test(root: Path, args: argparse.Namespace, report: Report) -> None:
    # Every GPU test runs with API validation (TESTING.md); FE_GPU picks the adapter (CI: warp).
    os.environ.setdefault("FE_GPU_DEBUG", "layer")
    # DirectStorage tests and packaged runs use the runtime when it can be fetched.
    dstorage.ensure(root)
    ctx = suites.Context(root, project.load(root, args.project))
    suite: str = args.suite
    if suite in ("unit", "all"):
        suites.unit(ctx, report, quick=getattr(args, "quick", False))
    if suite in ("firewall", "all"):
        suites.firewall_suite(ctx, report)
    if suite in ("cook", "all"):
        suites.cook_suite(ctx, report)
    if suite in ("smoke", "all"):
        suites.smoke(ctx, report, suites.Mode(args.mode))
    if suite in ("golden", "all"):
        suites.golden_suite(ctx, report)
    if suite in ("broker", "all"):
        suites.broker_suite(ctx, report)
    if suite in ("replay", "all"):
        files: list[Path] | None = getattr(args, "file", None)
        if getattr(args, "update", False):
            suites.update_committed_replays(ctx, report)
        else:
            suites.replay_suite(ctx, report, [f.resolve() for f in files] if files else None)


def _perf(root: Path, args: argparse.Namespace) -> int:
    if args.perf_command == "run":
        ctx = suites.Context(root, project.load(root, args.project))
        staged, exe_name = suites.package_build(ctx, Config.DEVELOPMENT)
        maps: tuple[str | None, ...] = (None,)
        if not args.startup_only:
            maps = (
                None,
                *perf.GATE_MAPS,
                *perf.DATA_MAPS,
                *perf.GI_RUNS,
                *((perf.STRETCH_MAP,) if args.stretch else ()),
            )
        settings = perf.RunSettings(runs=args.runs, frames=args.frames, maps=maps)
        _, passed = perf.run(root, staged / exe_name, staged, settings)
        return 0 if passed else 1
    files: list[Path] = list(args.files)
    if not files:
        available = sorted(perf.results_dir(root).glob("*.json"))
        if len(available) < 2:
            raise FeError("need two results in perf/results to compare")
        files = available[-2:]
    if len(files) != 2:
        raise FeError("compare takes exactly two result files")
    return perf.compare_files(files[0], files[1])


def _gi_reference(root: Path, args: argparse.Namespace) -> int:
    from fetools import gi_reference  # noqa: PLC0415

    proj = project.load(root, args.project)
    staged, exe_name = suites.package_build(suites.Context(root, proj), Config.DEVELOPMENT)
    out = root / "test-results" / gi_reference.results_dir("gi-reference", args.gi_mode)
    passed = gi_reference.run(
        staged / exe_name, staged, proj.dir, out, args.demo, mode=args.gi_mode
    )
    print(f"fe gi-reference: {'passed' if passed else 'FAILED'} ({out / 'results.json'})")
    return 0 if passed else 1


def _gi_stability(root: Path, args: argparse.Namespace) -> int:
    from fetools import gi_reference, gi_stability  # noqa: PLC0415

    proj = project.load(root, args.project)
    staged, exe_name = suites.package_build(suites.Context(root, proj), Config.DEVELOPMENT)
    if args.gi_stability_command == "video":
        modes = args.modes.split(",")
        target = gi_stability.video(
            staged / exe_name,
            staged,
            proj.dir,
            root / "test-results" / "gi-video",
            args.path,
            modes=modes,
        )
        print(f"fe gi-stability video: {target} ({', '.join(modes)} from the left)")
        return 0
    out = root / "test-results" / gi_reference.results_dir("gi-stability", args.gi_mode)
    passed = gi_stability.run(
        staged / exe_name, staged, proj.dir, out, args.only, mode=args.gi_mode
    )
    print(f"fe gi-stability: {'passed' if passed else 'FAILED'} ({out / 'results.json'})")
    return 0 if passed else 1


def _dashboard(root: Path, args: argparse.Namespace) -> int:
    from fetools import dashboard  # noqa: PLC0415

    proj = project.load(root, args.project)
    render = None
    if args.render:
        ctx = suites.Context(root, proj)
        staged, exe_name = suites.package_build(ctx, Config.DEVELOPMENT)
        render = (staged / exe_name, staged)
    out, files = dashboard.export(root, proj.dir, render)
    print(f"fe dashboard: {len(files)} files in {out}")
    for name in files:
        print(f"  {name}")
    print(f"fe dashboard: open {out / 'index.html'} in a browser")
    return 0


def _golden(root: Path, args: argparse.Namespace) -> int:
    os.environ.setdefault("FE_GPU_DEBUG", "layer")
    report = Report()
    ctx = suites.Context(root, project.load(root, args.project))
    suites.golden_suite(ctx, report, update=args.action == "update", only=args.test)
    return report.finish(f"fe golden {args.action}")


def _dispatch_content(root: Path, args: argparse.Namespace) -> int | None:
    """`fe validate`, `fe ddc` and `fe import`; `None` for other commands."""
    command: str = args.command
    if command == "fuzz":
        return fuzz.run(root, _game_args(args.fuzz_args))
    if command == "validate":
        return validation.main(root, project.load(root, args.project))
    if command == "ddc":
        if args.action == "serve":
            return ddc.serve(root, _game_args(args.ddc_args))
        return ddc.warm(root, project.load(root, args.project))
    if command == "import":
        return importer.run(root, list(args.import_args), DEFAULT_PROJECT)
    return None


def dispatch(args: argparse.Namespace) -> int:
    root = repo_root()
    command: str = args.command
    if command == "doctor":
        return doctor.doctor(root)
    if command == "setup":
        return doctor.setup(root)
    if command == "perf":
        return _perf(root, args)
    if command == "gi-reference":
        return _gi_reference(root, args)
    if command == "gi-stability":
        return _gi_stability(root, args)
    if command == "shader":
        return shader.run(root, _game_args(args.shader_args))
    if command == "gpu":
        return gpu.report(root, _game_args(args.gpu_args))
    if command == "editor":
        proj = project.load(root, args.project)
        return editor_app.run(root, proj.dir, _game_args(args.editor_args))
    if command == "build":
        exe = cargo.build(_spec(args), project.load(root, args.project), target_root(root))
        print(exe)
        return 0
    if command == "run":
        spec = _spec(args)
        proj = project.load(root, args.project)
        if spec.target is Target.STANDALONE:
            ctx = suites.Context(root, proj)
            cwd, name = suites.package_build(ctx, spec.config, profiling=spec.profiling)
            exe = cwd / name
        else:
            exe = cargo.build(spec, proj, target_root(root))
            cwd = proj.dir
        return proc.run([str(exe), *_game_args(args.game_args)], cwd=cwd)
    if command == "cook":
        spec = BuildSpec(Target.STANDALONE, parse_config(args.config))
        result = cook.cook(
            root, project.load(root, args.project), spec, force=args.force, jobs=args.jobs
        )
        print(result.out_dir)
        return 0
    content = _dispatch_content(root, args)
    if content is not None:
        return content
    if command == "assets":
        return cook.registry(root, project.load(root, args.project), json_output=args.json)
    if command == "package":
        ctx = suites.Context(root, project.load(root, args.project))
        staged, _ = suites.package_build(
            ctx, parse_config(args.config), profiling=args.profiling, loose=args.loose
        )
        print(staged)
        return 0
    if command == "test":
        report = Report()
        _test(root, args, report)
        return report.finish("fe test")
    if command == "dashboard":
        return _dashboard(root, args)
    if command == "launcher":
        from fetools import launcher_gui  # noqa: PLC0415

        return launcher_gui.main(root, project.load(root, args.project).dir)
    if command == "golden":
        return _golden(root, args)
    if command == "lint":
        report = Report()
        lint.lint(root, project.load(root, args.project), report)
        return report.finish("fe lint")
    if command == "mcp":
        from fetools import broker  # noqa: PLC0415 - MCP SDK only for this command

        return broker.main(root, project.load(root, args.project))
    if command == "ci":
        return _ci(root, args)
    raise FeError(f"unknown command '{command}'")


def main(argv: Sequence[str] | None = None) -> int:
    # Redirected to a file, Windows' stdout is the ANSI code page: tools' output (a test runner's
    # check marks) must not crash the report that prints it.
    for stream in (sys.stdout, sys.stderr):
        if isinstance(stream, io.TextIOWrapper):
            stream.reconfigure(errors="replace")
    args = build_parser().parse_args(argv)
    try:
        return dispatch(args)
    except FeError as e:
        print(f"fe: error: {e}", file=sys.stderr)
        return 2
    except KeyboardInterrupt:
        return 130
