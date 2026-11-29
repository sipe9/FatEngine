"""`fe dashboard` export: STATUS.md tables, perf results and CI checks become data rows."""

import json
from pathlib import Path

from fetools import dashboard

ROOT = Path(__file__).resolve().parents[3]

STATUS = """
| # | Milestone | Main features | Exit demo | Status |
|---|---|---|---|---|
| M0 | Bootstrap | Repo | `fe build` | ✅ |
| M2 | Rendering bring-up | [RHI](x.md) | `Instances100k` | 🟨 |

| Step | Work | Status |
|---|---|---|
| M2.1 | RHI device bring-up: adapter selection (`--gpu auto\\|warp`) | ✅ |
| M2.2 | Swapchain present: flip model | ⬜ |
"""


def test_tables_parse_with_escaped_pipes_and_status_marks() -> None:
    milestones = dashboard.milestones(STATUS)
    assert [(m["id"], m["status"]) for m in milestones] == [
        ("M0", "done"),
        ("M2", "in progress"),
    ]
    assert milestones[1]["demo"] == "Instances100k"
    steps = dashboard.steps(STATUS)
    assert [(s["step"], s["status"]) for s in steps] == [("M2.1", "done"), ("M2.2", "planned")]
    assert steps[0]["title"] == "RHI device bring-up"
    assert "--gpu auto|warp" in steps[0]["work"]
    assert steps[0]["milestone"] == "M2"


def test_real_status_exports_every_table() -> None:
    status = (ROOT / "docs" / "STATUS.md").read_text(encoding="utf-8")
    ids = [m["id"] for m in dashboard.milestones(status)]
    assert ids[:3] == ["M0", "M1", "M2"]
    steps = dashboard.steps(status)
    assert any(s["step"] == "M2.1" and s["status"] == "done" for s in steps)
    assert all(s["status"] in dashboard.STATUS_WORDS.values() for s in steps)
    assert len(dashboard.features(status)) > 10


def test_perf_results_flatten_per_map_and_pass(tmp_path: Path) -> None:
    result = {
        "date": "2026-11-29T17:22:00+00:00",
        "commit": "abc",
        "machine": {"gpu": {"name": "GPU X"}},
        "metrics": {
            "cpu_frame_ms.median": 0.5,
            "gpu_pass_ms.overlay.median": 0.04,
            "Instances100k.cpu_frame_ms.median": 0.4,
            "Instances100k.gpu_pass_ms.scene.median": 1.4,
            "Instances100k.gpu_pass_ms.scene.p95": 1.5,
        },
        "gate": {"pass": True},
    }
    (tmp_path / "r.json").write_text(json.dumps(result), encoding="utf-8")
    runs, passes = dashboard.perf(tmp_path)
    by_map = {r["map"]: r for r in runs}
    assert by_map["Boot"]["cpu_median_ms"] == 0.5
    assert by_map["Instances100k"]["instances"] == 100_000
    assert by_map["Instances100k"]["gate_pass"] is True
    assert {(p["map"], p["pass"], p["median_ms"]) for p in passes} == {
        ("Boot", "overlay", 0.04),
        ("Instances100k", "scene", 1.4),
    }


def test_offline_copy_embeds_the_data_and_fills_every_placeholder(tmp_path: Path) -> None:
    (tmp_path / "milestones.json").write_text(
        json.dumps({"rows": [{"id": "M0", "status": "done"}], "meta": []}), encoding="utf-8"
    )
    (tmp_path / "renders.json").write_text(
        json.dumps({"rows": [{"id": "x", "file": "render-x.png", "url": "/_blob/abc"}]}),
        encoding="utf-8",
    )
    index = dashboard.build_local(ROOT, tmp_path)
    html = index.read_text(encoding="utf-8")
    assert "{{" not in html, "font placeholders are filled"
    assert "window.FE_LOCAL_DATA" in html and '"M0"' in html
    assert '"url": "render-x.png"' in html, "images point at files next to index.html"
    assert (tmp_path / "fonts" / "AtkinsonHyperlegibleNext.ttf").is_file()
    assert html.count("<script>") >= 3
