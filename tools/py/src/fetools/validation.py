"""Content validation (asset-pipeline.md: validation): the cooker's built-in rules plus the
project's own Python rules, as one list of findings.

A project rule is a module in `<project>/Validation/` with a function
`check(assets: list[dict]) -> list[dict]`. It receives the summary of every asset that
`fe-cook validate --json` reports (`guid`, `kind`, `name`, `path`, and per kind `width`,
`height`, `usage`, `srgb`, `triangles`, `submeshes`, `nodes`, `textures`) and returns findings
with `severity` (`error` or `warning`), `asset`, `rule` and `message`. A rule that raises is
an error finding itself, so a broken rule cannot pass silently."""

import importlib.util
import json
import traceback
from dataclasses import dataclass
from pathlib import Path
from typing import Any, cast

from fetools import cook, proc
from fetools.errors import FeError
from fetools.project import Project

RULES_DIR = "Validation"


@dataclass(frozen=True, order=True)
class Finding:
    severity: str
    asset: str
    rule: str
    message: str

    def line(self) -> str:
        return f"{self.severity}: {self.asset} [{self.rule}]: {self.message}"


def _finding(raw: object, source: str) -> Finding:
    if not isinstance(raw, dict):
        return Finding("error", source, "validation.rule", f"returned {raw!r}, not a finding")
    item = cast(dict[str, Any], raw)
    severity = str(item.get("severity", "error"))
    if severity not in ("error", "warning"):
        severity = "error"
    return Finding(
        severity,
        str(item.get("asset", "")),
        str(item.get("rule", source)),
        str(item.get("message", "")),
    )


def run_python_rules(rules_dir: Path, assets: list[dict[str, Any]]) -> list[Finding]:
    """Runs every `*.py` rule in `rules_dir` over `assets`."""
    findings: list[Finding] = []
    if not rules_dir.is_dir():
        return findings
    for path in sorted(rules_dir.glob("*.py")):
        source = f"python:{path.stem}"
        try:
            spec = importlib.util.spec_from_file_location(f"fe_rule_{path.stem}", path)
            if spec is None or spec.loader is None:
                raise ImportError(f"cannot load {path}")
            module = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(module)
            check = getattr(module, "check", None)
            if not callable(check):
                raise TypeError("no check(assets) function")
            returned: object = check(assets)
            items = cast(list[object], returned) if isinstance(returned, list) else []
            if returned is not None and not isinstance(returned, list):
                raise TypeError(f"check() returned {type(returned).__name__}, not a list")
            findings.extend(_finding(raw, source) for raw in items)
        except Exception as e:  # any failure of project code is a finding
            last = traceback.format_exception_only(type(e), e)[-1].strip()
            findings.append(
                Finding("error", str(path.name), "validation.rule", f"rule failed: {last}")
            )
    return findings


def validate(root: Path, project: Project) -> tuple[list[Finding], int]:
    """Built-in and project rules: (findings sorted, asset count)."""
    exe = cook.build_cooker(root)
    result = proc.capture([str(exe), "validate", "--project", str(project.dir), "--json"])
    if result.returncode not in (0, 1):
        raise FeError(f"fe-cook validate failed:\n{result.stdout}{result.stderr}")
    report = cast(dict[str, Any], json.loads(result.stdout))
    assets = cast(list[dict[str, Any]], report["assets"])
    findings = [_finding(f, "fe-cook") for f in cast(list[object], report["findings"])]
    findings += run_python_rules(project.dir / RULES_DIR, assets)
    return sorted(findings), len(assets)


def main(root: Path, project: Project) -> int:
    findings, count = validate(root, project)
    for f in findings:
        print(f.line())
    errors = sum(f.severity == "error" for f in findings)
    print(f"fe validate: {count} assets, {errors} errors, {len(findings) - errors} warnings")
    return 1 if errors else 0
