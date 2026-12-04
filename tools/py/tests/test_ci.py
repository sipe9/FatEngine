from pathlib import Path

from fetools.report import Report
from fetools.suites import (
    GPU_TESTS_SLOWEST,
    cargo_test_executables,
    feature_gated_packages,
    lock_bumps_packages,
    slowest_first,
    touches_rendering,
)


def _crate(root: Path, folder: str, name: str, source: str) -> None:
    crate = root / folder
    (crate / "src").mkdir(parents=True)
    (crate / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n', encoding="utf-8")
    (crate / "src" / "lib.rs").write_text(source, encoding="utf-8")


def test_only_crates_with_feature_gated_code_rerun_with_all_features(tmp_path: Path) -> None:
    _crate(tmp_path, "engine/core", "fe_core", '#[cfg(feature = "editor")]\nfn a() {}\n')
    _crate(tmp_path, "engine/game", "fe_game", 'if cfg!(not(feature = "automation")) {}\n')
    _crate(tmp_path, "engine/ui", "fe_ui", '#[cfg_attr(feature = "x", derive(Debug))]\n')
    _crate(tmp_path, "tools/any", "fe_any", '#[cfg(any(test, feature = "y"))]\n')
    _crate(tmp_path, "engine/math", "fe_math", "#[cfg(test)]\nmod tests {}\n// feature = no\n")
    assert feature_gated_packages(tmp_path) == ["fe_any", "fe_core", "fe_game", "fe_ui"]


def test_report_times_checks_and_saves_them(tmp_path: Path) -> None:
    report = Report()
    report.add("a", [])
    report.check("b", 1)
    path = tmp_path / "ci.json"
    report.save(path, "abc")
    text = path.read_text(encoding="utf-8")
    assert '"seconds"' in text
    assert report.failed == ["b"]
    assert report.finish("t") == 1


def test_the_quick_tier_runs_the_slow_gpu_tests_only_for_render_side_changes() -> None:
    assert not touches_rendering([])
    assert not touches_rendering(["editor/ui/src/main.tsx", "engine/reflect/src/lib.rs"])
    assert not touches_rendering(["engine/renderer_notes.md", "docs/features/render.md"])
    assert touches_rendering(["docs/STATUS.md", "engine/render/src/gi.rs"])
    assert touches_rendering(["engine/content/Shaders/Probes.hlsli"])
    assert touches_rendering(["tools/gpu_tests/tests/gi_probes.rs"])
    # The lock counts when an external package changes, not for our crates' dependency lists.
    internal = '@@ -1 +1 @@\n name = "fe_editor_ipc"\n dependencies = [\n+ "fe_asset",\n'
    bump = '-version = "1.0.1"\n+version = "1.0.2"\n-checksum = "ab"\n+checksum = "cd"\n'
    assert not lock_bumps_packages(internal)
    assert lock_bumps_packages(bump)
    assert not touches_rendering(["Cargo.lock"], internal)
    assert touches_rendering(["Cargo.lock"], bump)
    assert touches_rendering(["Cargo.lock"], None)
    assert touches_rendering(None)


def test_gpu_tests_start_slowest_first() -> None:
    root = Path(__file__).resolve().parents[3]
    binaries = sorted(p.stem for p in (root / "tools" / "gpu_tests" / "tests").glob("*.rs"))
    assert set(GPU_TESTS_SLOWEST) <= set(binaries), "a renamed GPU test binary"
    ordered = slowest_first(binaries)
    assert ordered[: len(GPU_TESTS_SLOWEST)] == list(GPU_TESTS_SLOWEST)
    assert sorted(ordered) == binaries


def test_test_executables_come_from_cargo_json() -> None:
    lines = [
        '{"reason":"compiler-artifact","target":{"name":"scene","kind":["test"]},'
        '"executable":"C:/t/scene-1.exe"}',
        '{"reason":"compiler-artifact","target":{"name":"fe_gpu_tests","kind":["lib"]},'
        '"executable":"C:/t/lib.exe"}',
        '{"reason":"compiler-artifact","target":{"name":"vtex","kind":["test"]},"executable":null}',
        "not json",
        '{"reason":"build-finished","success":true}',
    ]
    assert cargo_test_executables("\n".join(lines)) == {"scene": Path("C:/t/scene-1.exe")}
