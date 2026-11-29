"""Typed access to parsed TOML documents."""

from typing import cast


def table(value: object) -> dict[str, object] | None:
    """`value` as a TOML table (TOML table keys are always strings), or None."""
    if isinstance(value, dict):
        return cast("dict[str, object]", value)
    return None
