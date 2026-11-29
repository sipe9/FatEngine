from fetools.buildcfg import BuildSpec, Config, Target
from fetools.firewall import parse_cargo_tree, violations

TREE = """\
sample_game v0.1.0 (C:\\p\\projects\\SampleGame)
fe_game v0.1.0 (C:\\p\\engine\\game)
fe_core v0.1.0 (C:\\p\\engine\\core)
tracing v0.1.44
fe_core v0.1.0 (C:\\p\\engine\\core) (*)

"""


def test_parse_cargo_tree() -> None:
    assert parse_cargo_tree(TREE) == {"sample_game", "fe_game", "fe_core", "tracing"}


def test_clean_packaged_tree_has_no_violations() -> None:
    crates = parse_cargo_tree(TREE)
    for config in Config:
        assert violations(crates, BuildSpec(Target.STANDALONE, config)) == []


def test_tool_and_editor_crates_are_forbidden_in_packaged() -> None:
    crates = {"fe_game", "fe_cook", "fe_editor_model"}
    spec = BuildSpec(Target.STANDALONE, Config.TEST)
    assert violations(crates, spec) == ["fe_cook", "fe_editor_model"]


def test_automation_forbidden_only_in_shipping() -> None:
    crates = {"fe_game", "fe_mcp", "fe_automation"}
    assert violations(crates, BuildSpec(Target.STANDALONE, Config.TEST)) == []
    assert violations(crates, BuildSpec(Target.STANDALONE, Config.SHIPPING)) == [
        "fe_automation",
        "fe_mcp",
    ]


def test_editor_builds_are_not_firewalled() -> None:
    assert violations({"fe_cook"}, BuildSpec(Target.EDITOR, Config.DEVELOPMENT)) == []
