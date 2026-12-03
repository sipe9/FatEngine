"""The editor app (`fe-editor`, `editor/app`) and its web UI (`editor/ui`): installing the UI's
npm packages, building the UI with Vite, building the app, running it (`fe editor`), and its
automated smoke run (`fe-editor --auto`, in `fe ci`)."""

import json
import os
import shutil
from pathlib import Path
from typing import cast

from fetools import proc
from fetools.errors import FeError
from fetools.paths import exe_name, target_root

UI_DIR = Path("editor") / "ui"
# fe-editor's exit code when the WebView2 runtime is not installed (EXIT_NO_WEBVIEW2).
EXIT_NO_WEBVIEW2 = 3


def npm() -> Path:
    found = shutil.which("npm")
    if found is None:
        raise FeError("npm not found on PATH (install Node.js 22.18 or later; run `fe doctor`)")
    return Path(found)


def ensure_ui_packages(root: Path) -> None:
    """Installs the UI's npm packages (`npm ci`) when they are missing or older than the lock
    file."""
    ui = root / UI_DIR
    lock = ui / "package-lock.json"
    installed = ui / "node_modules" / ".package-lock.json"
    if installed.is_file() and installed.stat().st_mtime >= lock.stat().st_mtime:
        return
    result = proc.capture([str(npm()), "ci", "--no-audit", "--no-fund"], cwd=ui, timeout=600)
    if result.returncode != 0:
        output = (result.stdout + result.stderr).strip()
        raise FeError(f"npm ci in {UI_DIR.as_posix()} failed:\n{output}")


def build_ui(root: Path) -> Path:
    """Builds the UI (`vite build`); returns its `dist` folder."""
    ensure_ui_packages(root)
    ui = root / UI_DIR
    result = proc.capture([str(npm()), "run", "build"], cwd=ui, timeout=300)
    if result.returncode != 0:
        output = (result.stdout + result.stderr).strip()
        raise FeError(f"the editor UI does not build:\n{output}")
    return ui / "dist"


def build_app(root: Path) -> Path:
    """Builds `fe-editor` (dev profile); returns the executable."""
    manifest = root / "Cargo.toml"
    code = proc.run(["cargo", "build", "-p", "fe_editor", "--manifest-path", str(manifest)])
    if code != 0:
        raise FeError(f"building fe-editor failed (exit code {code})")
    return target_root(root) / "debug" / exe_name("fe-editor")


def run(root: Path, project_dir: Path, extra: list[str]) -> int:
    """`fe editor`: builds the UI (unless it comes from a dev server) and the app, and runs
    it."""
    if "--ui-url" not in extra:
        build_ui(root)
    exe = build_app(root)
    return proc.run([str(exe), "--project", str(project_dir), *extra], cwd=root)


def report_problems(report: dict[str, object]) -> list[str]:
    """The failed steps of an `--auto` report (empty: it passed)."""
    steps = report.get("steps")
    if not isinstance(steps, list):
        return ["the report has no steps"]
    problems: list[str] = []
    for step in cast(list[dict[str, object]], steps):
        if step.get("ok") is not True:
            problems.append(f"{step.get('step')}: {step.get('error')}")
    page = report.get("page_after_failure")
    if problems and page is not None:
        problems.append(f"the page after the failure: {json.dumps(page)}")
    if report.get("passed") is not True and not problems:
        problems.append("the run did not pass")
    return problems


def smoke_problems(root: Path, project_dir: Path, out: Path) -> list[str] | None:
    """Builds the UI and the app, and drives the UI through the smoke scenario (on a copy of
    the content). Problems, if any; `None` when skipped (no WebView2 runtime, outside CI)."""
    try:
        build_ui(root)
        exe = build_app(root)
    except FeError as e:
        return [str(e)]
    report_path = out / "fe-editor-auto.json"
    report_path.unlink(missing_ok=True)
    result = proc.capture(
        [str(exe), "--project", str(project_dir), "--auto", str(report_path)],
        cwd=root,
        timeout=300,
    )
    if result.returncode == EXIT_NO_WEBVIEW2:
        if os.environ.get("CI"):
            return ["the WebView2 runtime is required in CI but not installed"]
        return None
    if not report_path.is_file():
        output = (result.stdout + result.stderr).strip().splitlines()
        return [f"no report (exit code {result.returncode})", *output[-20:]]
    report: dict[str, object] = json.loads(report_path.read_text(encoding="utf-8"))
    problems = report_problems(report)
    if result.returncode != 0 and not problems:
        problems.append(f"exit code {result.returncode}")
    return problems
