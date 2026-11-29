import json
from pathlib import Path

import pytest

from fetools import broker
from fetools.errors import FeError
from fetools.mcpclient import ToolResult
from fetools.project import Project


def test_proxy_tool_adds_optional_instance_argument() -> None:
    definition = {
        "name": "input_key",
        "description": "Press a key",
        "inputSchema": {
            "type": "object",
            "properties": {"key": {"type": "string"}},
            "required": ["key"],
        },
    }
    tool = broker.proxy_tool(definition)
    schema = tool.model_dump(by_alias=True)["inputSchema"]
    assert set(schema["properties"]) == {"key", "instance"}
    assert schema["required"] == ["key"], "instance stays optional"
    assert "instance" not in definition["inputSchema"]["properties"], "input not mutated"


def test_convert_content_keeps_images_and_text() -> None:
    result = ToolResult(
        content=[
            {"type": "image", "data": "aGk=", "mimeType": "image/png"},
            {"type": "text", "text": "{}"},
        ],
        is_error=False,
    )
    converted = broker.convert_content(result)
    assert [c.type for c in converted] == ["image", "text"]


def test_broker_tool_names_are_prefixed_and_unique() -> None:
    names = [t.name for t in broker.BROKER_TOOLS]
    assert len(names) == len(set(names))
    assert all(n.startswith("fe_") for n in names), "never collide with instance tool names"


def _broker(tmp_path: Path) -> broker.Broker:
    project = Project(name="Game", dir=tmp_path, guid="g", startup_map="Maps/Boot")
    return broker.Broker(tmp_path, project, scratch=tmp_path / "scratch")


def test_discoverable_skips_stale_and_invalid_files(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    agents = tmp_path / "agents"
    agents.mkdir()
    monkeypatch.setattr(broker, "AGENTS_DIR", agents)
    (agents / "garbage.json").write_text("not json", encoding="utf-8")
    (agents / "stale.json").write_text(
        json.dumps(
            {
                "format": "fe.agent",
                "version": 1,
                "pid": 999999,
                "project": "Game",
                "mode": "packaged",
                "url": "http://127.0.0.1:9/mcp",  # discard port: nothing listens
                "token": "t",
                "tier": "interact",
            }
        ),
        encoding="utf-8",
    )
    assert _broker(tmp_path).discoverable() == []


def test_resolve_without_instances_explains_what_to_do(tmp_path: Path) -> None:
    with pytest.raises(FeError, match="fe_launch"):
        _broker(tmp_path).resolve(None)
    with pytest.raises(FeError, match="fe_launch"):
        _broker(tmp_path).call_proxied("engine_info", {})
