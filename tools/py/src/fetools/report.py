"""Pass/fail collection for `fe test` / `fe lint`."""

import json
import sys
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path


@dataclass
class Report:
    results: list[tuple[str, list[str]]] = field(default_factory=lambda: [])

    def add(self, name: str, problems: list[str]) -> None:
        self.results.append((name, problems))
        status = "PASS" if not problems else "FAIL"
        print(f"[{status}] {name}", flush=True)
        for problem in problems:
            print(f"         - {problem}", flush=True)

    def check(self, name: str, exit_code: int) -> None:
        self.add(name, [] if exit_code == 0 else [f"exit code {exit_code}"])

    @property
    def failed(self) -> list[str]:
        return [name for name, problems in self.results if problems]

    def save(self, path: Path, commit: str) -> None:
        """Writes the checks as JSON (the status dashboard reads `test-results/fe-ci.json`)."""
        path.parent.mkdir(parents=True, exist_ok=True)
        data = {
            "finished": datetime.now(UTC).isoformat(timespec="seconds"),
            "commit": commit,
            "checks": [{"name": n, "problems": p} for n, p in self.results],
        }
        text = json.dumps(data, indent=1) + "\n"
        path.write_text(text, encoding="utf-8", newline="\n")

    def finish(self, title: str) -> int:
        failed = self.failed
        total = len(self.results)
        print(f"\n{title}: {total - len(failed)}/{total} passed", file=sys.stderr)
        for name in failed:
            print(f"  FAILED: {name}", file=sys.stderr)
        return 1 if failed else 0
