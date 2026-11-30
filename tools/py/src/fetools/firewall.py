"""Dependency firewall: packaged builds must not link editor/tool code (D-019), and shipping
builds must not link automation/agent-control code (D-020)."""

from collections.abc import Iterable

from fetools.buildcfg import BuildSpec, Config, Target

# Tool and editor crates: never in any packaged build.
FORBIDDEN_PACKAGED: frozenset[str] = frozenset(
    {
        "fe_cook",
        "fe_ddc",
        "fe_fuzz",
        "fe_import",
        "fe_py",
        "fe_ref",
        "fe_shader",
        "fe_vgeo_build",
        "fe_vgeo_tool",
    }
)
FORBIDDEN_PACKAGED_PREFIXES: tuple[str, ...] = ("fe_editor",)

# Automation / MCP: additionally forbidden in shipping.
FORBIDDEN_SHIPPING: frozenset[str] = frozenset({"fe_automation", "fe_mcp"})


def parse_cargo_tree(output: str) -> set[str]:
    """Crate names from `cargo tree --prefix none --format {p}` output."""
    crates: set[str] = set()
    for raw in output.splitlines():
        line = raw.strip()
        if not line or line.startswith(("[", "(")):
            continue
        crates.add(line.split()[0])
    return crates


def violations(crates: Iterable[str], spec: BuildSpec) -> list[str]:
    """Forbidden crates present in a build, sorted."""
    if spec.target is not Target.STANDALONE:
        return []
    found: set[str] = set()
    for crate in crates:
        if crate in FORBIDDEN_PACKAGED or crate.startswith(FORBIDDEN_PACKAGED_PREFIXES):
            found.add(crate)
        if spec.config is Config.SHIPPING and crate in FORBIDDEN_SHIPPING:
            found.add(crate)
    return sorted(found)
