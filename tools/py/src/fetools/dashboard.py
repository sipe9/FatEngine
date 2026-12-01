"""`fe dashboard`: exports the engine's status as data files for the status dashboard.

Sources (one place each, nothing typed twice):
- `docs/STATUS.md`: the milestone table, the current milestone's step table and the feature table;
- `perf/results/*.json`: every performance result (CPU frame times, GPU passes, the M2.7 gate);
- `test-results/fe-ci.json`: the checks of the last `fe ci` run (written by `fe ci`);
- with `--render`: showcase frames rendered now by the packaged game on the local GPU, plus the
  golden references (WARP) from `<project>/Tests/golden/`.

Output: `test-results/dashboard/` with `milestones.json`, `steps.json`, `features.json`,
`perf_runs.json`, `perf_passes.json`, `checks.json`, `renders.json` and the render PNGs (each JSON
file is `{"rows": [...], "meta": [...]}`), plus `index.html`: an offline copy of the dashboard
built from `tools/dashboard/page.html`, the source of the published page.
"""

from __future__ import annotations

import json
import re
import shutil
import tempfile
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, cast

from fetools import proc, runner
from fetools.errors import FeError

STATUS_WORDS = {"✅": "done", "🟨": "in progress", "⬜": "planned", "⏸": "deferred"}


def _cells(line: str) -> list[str]:
    """Cells of a Markdown table row (an escaped pipe inside a cell is a literal pipe)."""
    inner = line.strip().removeprefix("|").removesuffix("|")
    return [c.strip().replace("\\|", "|") for c in re.split(r"(?<!\\)\|", inner)]


def _plain(text: str) -> str:
    """Markdown cell → plain text (links and code marks removed)."""
    text = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", text)
    text = text.replace("**", "").replace("`", "")
    return re.sub(r"\s+", " ", text).strip()


def markdown_table(text: str, header_start: str) -> list[list[str]]:
    """Rows of the first table whose header line starts with `header_start`."""
    lines = text.splitlines()
    for i, line in enumerate(lines):
        if line.startswith(header_start):
            rows: list[list[str]] = []
            for row in lines[i + 2 :]:
                if not row.startswith("|"):
                    break
                rows.append(_cells(row))
            return rows
    raise FeError(f"STATUS.md: no table starting with {header_start!r}")


def status_word(cell: str) -> str:
    for mark, word in STATUS_WORDS.items():
        if mark in cell:
            return word
    return "planned"


def milestones(status: str) -> list[dict[str, Any]]:
    rows = markdown_table(status, "| # | Milestone |")
    return [
        {
            "id": r[0],
            "order": i,
            "name": _plain(r[1]),
            "demo": _plain(r[3]),
            "status": status_word(r[4]),
        }
        for i, r in enumerate(rows)
    ]


def markdown_tables(text: str, header_start: str) -> list[list[str]]:
    """Rows of every table whose header line starts with `header_start`, in order."""
    lines = text.splitlines()
    rows: list[list[str]] = []
    for i, line in enumerate(lines):
        if line.startswith(header_start):
            for row in lines[i + 2 :]:
                if not row.startswith("|"):
                    break
                rows.append(_cells(row))
    return rows


def _short(work: str) -> str:
    """A step's title: its text up to the first colon, or its first words."""
    head = work.split(":", 1)[0].strip()
    if 8 <= len(head) <= 60:
        return head
    words = work.split()
    out = ""
    for w in words:
        if len(out) + len(w) > 56:
            return out.rstrip(" ,;+") + "..."
        out += w + " "
    return out.strip()


def steps(status: str) -> list[dict[str, Any]]:
    """Every milestone's step plan (M1.1, M2.1, ...)."""
    out: list[dict[str, Any]] = []
    for i, r in enumerate(markdown_tables(status, "| Step | Work | Status |")):
        work = _plain(r[1])
        out.append(
            {
                "step": r[0],
                "milestone": r[0].split(".", 1)[0],
                "order": i,
                "title": _short(work),
                "work": work,
                "status": status_word(r[2]),
            }
        )
    return out


def features(status: str) -> list[dict[str, Any]]:
    rows = markdown_table(status, "| Feature | Doc | Milestone | Status |")
    return [
        {"feature": _plain(r[0]), "milestone": _plain(r[2]), "status": status_word(r[3])}
        for r in rows
    ]


def _map_name(prefix: str) -> str:
    return prefix or "Boot"


INSTANCES = {
    "Boot": 0,
    "Instances1k": 1000,
    "Instances10k": 10_000,
    "Instances100k": 100_000,
    "Instances1M": 1_000_000,
}


def perf(results_dir: Path) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """One row per (result, map) with CPU figures, and one per (result, map, GPU pass)."""
    runs: list[dict[str, Any]] = []
    passes: list[dict[str, Any]] = []
    for path in sorted(results_dir.glob("*.json")):
        result = cast("dict[str, Any]", json.loads(path.read_text(encoding="utf-8")))
        metrics = cast("dict[str, float]", result.get("metrics", {}))
        gate = cast("dict[str, Any] | None", result.get("gate"))
        base = {
            "result": path.stem,
            "date": str(result.get("date", ""))[:10],
            "commit": str(result.get("commit", "")),
            "gpu": str(
                cast("dict[str, Any]", result.get("machine", {})).get("gpu", {}).get("name")
            ),
        }
        by_map: dict[str, dict[str, float]] = {}
        for name, value in metrics.items():
            head, _, rest = name.partition(".")
            if head.startswith("Instances"):
                by_map.setdefault(head, {})[rest] = value
            else:
                by_map.setdefault("", {})[name] = value
        for prefix, values in by_map.items():
            map_name = _map_name(prefix)
            runs.append(
                {
                    **base,
                    "map": map_name,
                    "instances": INSTANCES.get(map_name, 0),
                    "cpu_median_ms": values.get("cpu_frame_ms.median"),
                    "cpu_p95_ms": values.get("cpu_frame_ms.p95"),
                    "gate_pass": None if gate is None else bool(gate.get("pass")),
                }
            )
            for name, value in values.items():
                if name.startswith("gpu_pass_ms.") and name.endswith(".median"):
                    pass_name = name[len("gpu_pass_ms.") : -len(".median")]
                    passes.append({**base, "map": map_name, "pass": pass_name, "median_ms": value})
    return runs, passes


def checks(root: Path) -> list[dict[str, Any]]:
    path = root / "test-results" / "fe-ci.json"
    if not path.is_file():
        return []
    data = cast("dict[str, Any]", json.loads(path.read_text(encoding="utf-8")))
    out: list[dict[str, Any]] = []
    for c in cast("list[dict[str, Any]]", data.get("checks", [])):
        name = str(c["name"])
        group = name.split(":", 1)[0] if ":" in name else "other"
        out.append(
            {
                "group": group,
                "check": name.split(":", 1)[-1].strip(),
                "passed": not c.get("problems"),
                "run": str(data.get("finished", ""))[:16],
                "commit": str(data.get("commit", "")),
            }
        )
    return out


@dataclass(frozen=True)
class Showcase:
    id: str
    title: str
    map: str
    frames: int
    # Extra game arguments (debug views).
    args: tuple[str, ...] = ()


SHOWCASE = (
    Showcase(
        "lights1k", "Lights1k: 1,000 point lights, clustered culling (M6.3)", "Maps/Lights1k", 120
    ),
    Showcase(
        "lights1k-count",
        "Lights1k: lights per froxel (--light-debug count)",
        "Maps/Lights1k",
        120,
        ("--light-debug", "count"),
    ),
    Showcase(
        "vgeofield",
        "VGeoField: 1.26 billion source triangles of virtual geometry (M4)",
        "Maps/VGeoField",
        300,
    ),
    Showcase(
        "vgeofield-clusters",
        "VGeoField: virtual geometry clusters (--vgeo-debug clusters)",
        "Maps/VGeoField",
        300,
        ("--vgeo-debug", "clusters"),
    ),
    Showcase("vtgallery", "VTGallery: streamed 8K virtual textures (M5)", "Maps/VTGallery", 60),
    Showcase(
        "vtgallery-mip",
        "VTGallery: the texture level each pixel samples (--vt-debug mip)",
        "Maps/VTGallery",
        60,
        ("--vt-debug", "mip"),
    ),
    Showcase(
        "importedscene",
        "ImportedScene: glTF through the asset pipeline (M3)",
        "Maps/ImportedScene",
        120,
    ),
    Showcase("instances100k", "100,000 GPU-culled instances (M2)", "Maps/Instances100k", 300),
    Showcase("instances1m", "1,000,000 instances (stretch scene)", "Maps/Instances1M", 300),
    Showcase("boot", "Boot map: input echo overlay (M1)", "Maps/Boot", 60),
)

_ADAPTER = re.compile(r"gpu ready adapter=(.+?) kind=")


def render_showcase(exe: Path, staged: Path, out: Path, commit: str) -> list[dict[str, Any]]:
    """Renders each showcase map at 1920x1080 on the local GPU (offscreen) and saves frames."""
    rows: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory(prefix="fe-dashboard-") as scratch:
        copy = runner.isolated_copy(staged, Path(scratch))
        for shot in SHOWCASE:
            png = out / f"render-{shot.id}.png"
            args = ["--map", shot.map, "--frames", str(shot.frames), "--headless"]
            args += ["--width", "1920", "--height", "1080", "--gpu", "auto"]
            args += list(shot.args)
            result = runner.run_game(
                copy / exe.name, [*args, "--screenshot-on-exit", str(png)], cwd=copy, timeout=600
            )
            if result.returncode != 0 or not png.is_file():
                raise FeError(f"render of {shot.map} failed:\n{result.output[-2000:]}")
            adapter = _ADAPTER.search(result.output)
            rows.append(
                {
                    "id": shot.id,
                    "file": png.name,
                    "title": shot.title,
                    "map": shot.map,
                    "adapter": adapter[1] if adapter else "unknown",
                    "size": "1920x1080",
                    "frames": shot.frames,
                    "commit": commit,
                    "kind": "showcase",
                }
            )
    return rows


def golden_renders(project_dir: Path, out: Path, commit: str) -> list[dict[str, Any]]:
    """The WARP golden references (what CI compares against)."""
    rows: list[dict[str, Any]] = []
    for png in sorted((project_dir / "Tests" / "golden").glob("*/warp/frame.png")):
        test = png.parent.parent.name
        name = f"golden-{test}.png"
        shutil.copyfile(png, out / name)
        rows.append(
            {
                "id": f"golden-{test}",
                "file": name,
                "title": f"Golden reference: {test}",
                "map": test,
                "adapter": "WARP (software)",
                "size": "640x360",
                "frames": 0,
                "commit": commit,
                "kind": "golden",
            }
        )
    return rows


SPIKE_TITLES = {
    "d018-overlap": "Editor UI host spike: a web menu composited over an engine viewport"
}


def spike_renders(root: Path, out: Path, commit: str) -> list[dict[str, Any]]:
    """Captures kept with spike reports (`docs/spikes/*.png`)."""
    rows: list[dict[str, Any]] = []
    for png in sorted((root / "docs" / "spikes").glob("*.png")):
        name = f"spike-{png.name}"
        shutil.copyfile(png, out / name)
        rows.append(
            {
                "id": f"spike-{png.stem}",
                "file": name,
                "title": SPIKE_TITLES.get(png.stem, f"Spike capture: {png.stem}"),
                "map": "tools/ui_spike",
                "adapter": "local GPU (see the spike report)",
                "size": "window capture",
                "frames": 0,
                "commit": commit,
                "kind": "spike",
            }
        )
    return rows


def _write(out: Path, name: str, rows: list[dict[str, Any]], meta: list[dict[str, str]]) -> None:
    text = json.dumps({"rows": rows, "meta": meta}, indent=1, ensure_ascii=False)
    (out / name).write_text(text + "\n", encoding="utf-8", newline="\n")


DATASETS = ("milestones", "steps", "features", "perf_runs", "perf_passes", "checks", "renders")


def page_source(root: Path, font_next: str, font_mono: str) -> str:
    """tools/dashboard/page.html (the published page's source) with its font URLs filled in."""
    page = (root / "tools" / "dashboard" / "page.html").read_text(encoding="utf-8")
    return page.replace("{{FONT_NEXT}}", font_next).replace("{{FONT_MONO}}", font_mono)


def build_local(root: Path, out: Path) -> Path:
    """An offline copy of the dashboard in `out/index.html`: the page with a local stand-in for
    the dashboard runtime, the exported data embedded, d3 and the fonts next to it."""
    src = root / "tools" / "dashboard"
    fonts = out / "fonts"
    fonts.mkdir(exist_ok=True)
    for font in ("AtkinsonHyperlegibleNext.ttf", "AtkinsonHyperlegibleMono.ttf", "OFL.txt"):
        shutil.copyfile(src / "fonts" / font, fonts / font)
    data: dict[str, Any] = {}
    for name in DATASETS:
        path = out / f"{name}.json"
        if path.is_file():
            data[name] = json.loads(path.read_text(encoding="utf-8"))
    for row in data.get("renders", {}).get("rows", []):
        row["url"] = row["file"]  # images sit next to index.html
    embedded = json.dumps(data, ensure_ascii=False).replace("</", "<\\/")
    page = page_source(
        root, "fonts/AtkinsonHyperlegibleNext.ttf", "fonts/AtkinsonHyperlegibleMono.ttf"
    )
    css = (src / "local.css").read_text(encoding="utf-8")
    d3 = (src / "vendor" / "d3.v7.min.js").read_text(encoding="utf-8")
    runtime = (src / "local.js").read_text(encoding="utf-8")
    parts = [
        "<!DOCTYPE html>",
        '<html lang="en">',
        "<head>",
        '<meta charset="utf-8">',
        '<meta name="viewport" content="width=device-width, initial-scale=1">',
        "<title>FatEngine status</title>",
        f"<style>\n{css}</style>",
        f"<script>\n{d3}\n</script>",
        f"<script>\nwindow.FE_LOCAL_DATA = {embedded};\n</script>",
        f"<script>\n{runtime}</script>",
        "</head>",
        "<body>",
        '<div id="dash-root">',
        page.rstrip("\n"),
        "</div>",
        "</body>",
        "</html>",
    ]
    index = out / "index.html"
    index.write_text("\n".join(parts) + "\n", encoding="utf-8", newline="\n")
    return index


def commit_of(root: Path) -> str:
    return proc.capture(["git", "rev-parse", "--short", "HEAD"], cwd=root).stdout.strip()


def export(
    root: Path, project_dir: Path, render: tuple[Path, Path] | None = None
) -> tuple[Path, list[str]]:
    """Writes the dashboard data; `render` = (staged exe, staged dir) to render showcase frames."""
    out = root / "test-results" / "dashboard"
    out.mkdir(parents=True, exist_ok=True)
    commit = commit_of(root)
    status = (root / "docs" / "STATUS.md").read_text(encoding="utf-8")
    now = datetime.now(UTC).isoformat(timespec="minutes")
    source = [{"label": "Exported", "value": now}, {"label": "Commit", "value": commit}]
    md = [*source, {"label": "Source", "value": "docs/STATUS.md"}]
    _write(out, "milestones.json", milestones(status), md)
    _write(out, "steps.json", steps(status), md)
    _write(out, "features.json", features(status), md)
    runs, passes = perf(root / "perf" / "results")
    pm = [*source, {"label": "Source", "value": "perf/results/*.json (fe perf run)"}]
    _write(out, "perf_runs.json", runs, pm)
    _write(out, "perf_passes.json", passes, pm)
    cm = [*source, {"label": "Source", "value": "test-results/fe-ci.json (last fe ci)"}]
    _write(out, "checks.json", checks(root), cm)
    renders = spike_renders(root, out, commit) + golden_renders(project_dir, out, commit)
    if render is not None:
        renders = render_showcase(render[0], render[1], out, commit) + renders
    elif (out / "renders.json").is_file():
        previous = json.loads((out / "renders.json").read_text(encoding="utf-8"))
        renders = [r for r in previous["rows"] if r.get("kind") == "showcase"] + renders
    rm = [*source, {"label": "Source", "value": "fe dashboard --render; Tests/golden"}]
    _write(out, "renders.json", renders, rm)
    build_local(root, out)
    return out, sorted(p.name for p in out.iterdir())
