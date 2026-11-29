"""Pass/fail collection for `fe test` / `fe lint`."""

import sys
from dataclasses import dataclass, field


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

    def finish(self, title: str) -> int:
        failed = self.failed
        total = len(self.results)
        print(f"\n{title}: {total - len(failed)}/{total} passed", file=sys.stderr)
        for name in failed:
            print(f"  FAILED: {name}", file=sys.stderr)
        return 1 if failed else 0
