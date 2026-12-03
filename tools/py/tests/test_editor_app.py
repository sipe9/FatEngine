"""The editor app's tooling: reading `fe-editor --auto` reports, and deciding when the UI's
npm packages need installing."""

import os
from pathlib import Path

import pytest

from fetools import editor_app


def test_a_passing_report_has_no_problems() -> None:
    report: dict[str, object] = {
        "passed": True,
        "steps": [{"step": "open", "ok": True}, {"step": "save", "ok": True}],
    }
    assert editor_app.report_problems(report) == []


def test_failed_steps_and_the_page_are_reported() -> None:
    report: dict[str, object] = {
        "passed": False,
        "steps": [
            {"step": "open", "ok": True},
            {"step": "save", "ok": False, "error": "timed out"},
        ],
        "page_after_failure": {"status": "Ready"},
    }
    problems = editor_app.report_problems(report)
    assert problems[0] == "save: timed out"
    assert '"status": "Ready"' in problems[1]


def test_a_report_that_did_not_pass_is_never_clean() -> None:
    assert editor_app.report_problems({"passed": False, "steps": []}) == ["the run did not pass"]
    assert editor_app.report_problems({"passed": True}) == ["the report has no steps"]


def test_packages_install_only_when_missing_or_stale(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    ui = tmp_path / editor_app.UI_DIR
    ui.mkdir(parents=True)
    lock = ui / "package-lock.json"
    lock.write_text("{}", encoding="utf-8")
    runs: list[list[str]] = []

    class Done:
        returncode = 0
        stdout = stderr = ""

    def capture(cmd: list[str], **_: object) -> Done:
        runs.append(cmd)
        installed = ui / "node_modules" / ".package-lock.json"
        installed.parent.mkdir(exist_ok=True)
        installed.write_text("{}", encoding="utf-8")
        return Done()

    monkeypatch.setattr(editor_app.proc, "capture", capture)
    monkeypatch.setattr(editor_app, "npm", lambda: Path("npm"))
    editor_app.ensure_ui_packages(tmp_path)
    assert len(runs) == 1 and runs[0][1] == "ci"
    editor_app.ensure_ui_packages(tmp_path)
    assert len(runs) == 1, "up to date: no second install"
    # A lock file newer than the installed packages installs again.
    future = lock.stat().st_mtime + 10
    os.utime(lock, (future, future))
    editor_app.ensure_ui_packages(tmp_path)
    assert len(runs) == 2
