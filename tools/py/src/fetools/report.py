"""Pass/fail collection for `fe test` / `fe lint`, with how long each check took."""

import json
import sys
import time
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path

# Slowest checks listed at the end of a run.
SLOWEST = 10


@dataclass
class Report:
    # (name, problems, seconds): a check's time runs from the previous check's end (checks are
    # sequential, so that is the work that produced it).
    results: list[tuple[str, list[str], float]] = field(default_factory=lambda: [])
    started: float = field(default_factory=time.monotonic)
    last: float = field(default_factory=time.monotonic)

    def add(self, name: str, problems: list[str]) -> None:
        now = time.monotonic()
        seconds = now - self.last
        self.last = now
        self.results.append((name, problems, seconds))
        status = "PASS" if not problems else "FAIL"
        print(f"[{status}] {name} ({seconds:.1f} s)", flush=True)
        for problem in problems:
            print(f"         - {problem}", flush=True)

    def check(self, name: str, exit_code: int) -> None:
        self.add(name, [] if exit_code == 0 else [f"exit code {exit_code}"])

    @property
    def failed(self) -> list[str]:
        return [name for name, problems, _ in self.results if problems]

    def save(self, path: Path, commit: str) -> None:
        """Writes the checks as JSON (the status dashboard reads `test-results/fe-ci.json`)."""
        path.parent.mkdir(parents=True, exist_ok=True)
        data = {
            "finished": datetime.now(UTC).isoformat(timespec="seconds"),
            "commit": commit,
            "seconds": round(time.monotonic() - self.started, 1),
            "checks": [
                {"name": n, "problems": p, "seconds": round(s, 1)} for n, p, s in self.results
            ],
        }
        text = json.dumps(data, indent=1) + "\n"
        path.write_text(text, encoding="utf-8", newline="\n")

    def finish(self, title: str) -> int:
        failed = self.failed
        total = len(self.results)
        elapsed = time.monotonic() - self.started
        print(
            f"\n{title}: {total - len(failed)}/{total} passed in {elapsed / 60:.1f} min",
            file=sys.stderr,
        )
        slowest = sorted(self.results, key=lambda r: r[2], reverse=True)[:SLOWEST]
        if total > SLOWEST:
            print("  slowest:", file=sys.stderr)
            for name, _, seconds in slowest:
                print(f"    {seconds:7.1f} s  {name}", file=sys.stderr)
        for name in failed:
            print(f"  FAILED: {name}", file=sys.stderr)
        return 1 if failed else 0
