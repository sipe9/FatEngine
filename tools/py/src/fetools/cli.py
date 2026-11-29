"""The `fe` command line (docs/features/python-tooling.md)."""

import argparse
import sys
from collections.abc import Sequence
from pathlib import Path

from fetools import cargo, doctor, lint, package, proc, project, suites
from fetools.buildcfg import BuildSpec, Config, Target, parse_config, parse_target
from fetools.errors import FeError
from fetools.paths import repo_root, staged_root, target_root
from fetools.report import Report

DEFAULT_PROJECT = "SampleGame"


def _add_project(p: argparse.ArgumentParser) -> None:
    p.add_argument("--project", default=DEFAULT_PROJECT, help="game project under projects/")


def _add_build_args(p: argparse.ArgumentParser, default_target: str = "editor") -> None:
    p.add_argument("--target", default=default_target, choices=[t.value for t in Target])
    p.add_argument("--config", default="development", choices=[c.value for c in Config])
    _add_project(p)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="fe", description="FatEngine developer CLI")
    sub = parser.add_subparsers(dest="command", required=True)

    sub.add_parser("doctor", help="check toolchains and SDKs")
    sub.add_parser("setup", help="one-time setup: LFS hooks, pinned Rust, Python env")

    _add_build_args(sub.add_parser("build", help="build a game project"))

    run = sub.add_parser("run", help="build and run (standalone targets run from the staged build)")
    _add_build_args(run)
    run.add_argument(
        "game_args", nargs=argparse.REMAINDER, help="arguments after -- go to the game"
    )

    pkg = sub.add_parser("package", help="build, (cook,) and stage a packaged build")
    pkg.add_argument("--config", default="test", choices=[c.value for c in Config])
    _add_project(pkg)

    test = sub.add_parser("test", help="run test suites")
    test.add_argument(
        "suite", nargs="?", default="all", choices=["unit", "firewall", "smoke", "all"]
    )
    test.add_argument("--mode", default="all", choices=[m.value for m in suites.Mode])
    _add_project(test)

    lint_p = sub.add_parser(
        "lint", help="formatting, clippy, ruff, pyright, cargo-deny, LFS hygiene"
    )
    _add_project(lint_p)

    ci = sub.add_parser("ci", help="everything CI runs: lint + all tests")
    _add_project(ci)
    return parser


def _spec(args: argparse.Namespace) -> BuildSpec:
    return BuildSpec(parse_target(args.target), parse_config(args.config))


def _game_args(raw: list[str]) -> list[str]:
    return raw[1:] if raw[:1] == ["--"] else raw


def _test(root: Path, args: argparse.Namespace, report: Report) -> None:
    ctx = suites.Context(root, project.load(root, args.project))
    suite: str = args.suite
    if suite in ("unit", "all"):
        suites.unit(ctx, report)
    if suite in ("firewall", "all"):
        suites.firewall_suite(ctx, report)
    if suite in ("smoke", "all"):
        suites.smoke(ctx, report, suites.Mode(args.mode))


def dispatch(args: argparse.Namespace) -> int:
    root = repo_root()
    command: str = args.command
    if command == "doctor":
        return doctor.doctor(root)
    if command == "setup":
        return doctor.setup(root)
    if command == "build":
        exe = cargo.build(_spec(args), project.load(root, args.project), target_root(root))
        print(exe)
        return 0
    if command == "run":
        spec = _spec(args)
        proj = project.load(root, args.project)
        exe = cargo.build(spec, proj, target_root(root))
        cwd = proj.dir
        if spec.target is Target.STANDALONE:
            cwd = package.stage(proj, spec, exe, staged_root(root))
            exe = cwd / exe.name
        return proc.run([str(exe), *_game_args(args.game_args)], cwd=cwd)
    if command == "package":
        spec = BuildSpec(Target.STANDALONE, parse_config(args.config))
        proj = project.load(root, args.project)
        exe = cargo.build(spec, proj, target_root(root))
        print(package.stage(proj, spec, exe, staged_root(root)))
        return 0
    if command == "test":
        report = Report()
        _test(root, args, report)
        return report.finish("fe test")
    if command == "lint":
        report = Report()
        lint.lint(root, project.load(root, args.project), report)
        return report.finish("fe lint")
    if command == "ci":
        report = Report()
        lint.lint(root, project.load(root, args.project), report)
        args.suite, args.mode = "all", "all"
        _test(root, args, report)
        return report.finish("fe ci")
    raise FeError(f"unknown command '{command}'")


def main(argv: Sequence[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        return dispatch(args)
    except FeError as e:
        print(f"fe: error: {e}", file=sys.stderr)
        return 2
    except KeyboardInterrupt:
        return 130
