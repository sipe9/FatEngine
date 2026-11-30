"""Project validation rules in Python."""

from pathlib import Path

from fetools.validation import run_python_rules

ASSETS = [
    {"kind": "texture", "name": "T_Rock", "width": 4096, "height": 4096},
    {"kind": "texture", "name": "Grass", "width": 512, "height": 512},
    {"kind": "mesh", "name": "Rock", "triangles": 12000},
]


def test_project_rules_report_findings(tmp_path: Path) -> None:
    rules = tmp_path / "Validation"
    rules.mkdir()
    (rules / "prefixes.py").write_text(
        "def check(assets):\n"
        "    return [\n"
        "        {'severity': 'warning', 'asset': a['name'], 'rule': 'team.prefix',\n"
        "         'message': 'textures start with T_'}\n"
        "        for a in assets if a['kind'] == 'texture' and not a['name'].startswith('T_')\n"
        "    ]\n"
    )
    findings = run_python_rules(rules, ASSETS)
    assert [(f.severity, f.asset, f.rule) for f in findings] == [
        ("warning", "Grass", "team.prefix")
    ]


def test_broken_rules_are_errors_not_silence(tmp_path: Path) -> None:
    rules = tmp_path / "Validation"
    rules.mkdir()
    (rules / "a_raises.py").write_text("def check(assets):\n    raise ValueError('boom')\n")
    (rules / "b_no_check.py").write_text("X = 1\n")
    (rules / "c_bad_item.py").write_text("def check(assets):\n    return ['oops']\n")
    findings = run_python_rules(rules, ASSETS)
    assert [f.severity for f in findings] == ["error", "error", "error"]
    assert "boom" in findings[0].message


def test_no_rules_directory_means_no_findings(tmp_path: Path) -> None:
    assert run_python_rules(tmp_path / "missing", ASSETS) == []
