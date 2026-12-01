from pathlib import Path

from fetools.report import Report
from fetools.suites import feature_gated_packages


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
