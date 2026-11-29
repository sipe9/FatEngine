"""Minimal MCP client over Streamable HTTP (stdlib only), used by `fe test` to drive game
instances exactly as agents do (D-020). The full MCP SDK is used by the `fe-mcp` broker (M1.6).
"""

import base64
import json
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from fetools.errors import FeError

PROTOCOL_VERSION = "2025-11-25"


class McpError(FeError):
    """A JSON-RPC level error or transport failure."""


class HttpStatusError(McpError):
    def __init__(self, status: int, message: str) -> None:
        super().__init__(f"HTTP {status}: {message}")
        self.status = status


@dataclass
class ToolResult:
    content: list[dict[str, Any]]
    is_error: bool

    def text(self) -> str:
        return "\n".join(str(c.get("text", "")) for c in self.content if c.get("type") == "text")

    def json(self) -> Any:
        return json.loads(self.text())

    def image_png(self) -> bytes:
        for item in self.content:
            if item.get("type") == "image":
                return base64.b64decode(str(item["data"]))
        raise McpError("tool result has no image content")


@dataclass
class Discovery:
    url: str
    token: str
    pid: int
    project: str
    mode: str
    tier: str

    @staticmethod
    def load(path: Path) -> "Discovery":
        data = json.loads(path.read_text(encoding="utf-8"))
        if data.get("format") != "fe.agent":
            raise McpError(f"{path} is not an fe.agent discovery file")
        return Discovery(
            url=str(data["url"]),
            token=str(data["token"]),
            pid=int(data["pid"]),
            project=str(data["project"]),
            mode=str(data["mode"]),
            tier=str(data["tier"]),
        )


def _parse_body(content_type: str, body: str, want_id: int | None) -> dict[str, Any] | None:
    if not body.strip():
        return None
    if "text/event-stream" in content_type:
        for line in body.splitlines():
            if not line.startswith("data:"):
                continue
            payload = line[5:].strip()
            if not payload:
                continue
            message: dict[str, Any] = json.loads(payload)
            if want_id is None or message.get("id") == want_id:
                return message
        return None
    parsed: dict[str, Any] = json.loads(body)
    return parsed


@dataclass
class McpClient:
    url: str
    token: str | None
    timeout: float = 60.0
    session_id: str | None = None
    protocol_version: str | None = None
    _next_id: int = field(default=1)

    def _post(self, payload: dict[str, Any]) -> dict[str, Any] | None:
        headers = {
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
        }
        if self.token is not None:
            headers["Authorization"] = f"Bearer {self.token}"
        if self.session_id:
            headers["Mcp-Session-Id"] = self.session_id
        if self.protocol_version:
            headers["MCP-Protocol-Version"] = self.protocol_version
        request = urllib.request.Request(
            self.url, data=json.dumps(payload).encode(), headers=headers, method="POST"
        )
        try:
            with urllib.request.urlopen(request, timeout=self.timeout) as response:
                session = response.headers.get("mcp-session-id")
                if session:
                    self.session_id = session
                body = response.read().decode("utf-8", errors="replace")
                content_type = response.headers.get("content-type", "")
        except urllib.error.HTTPError as e:
            raise HttpStatusError(e.code, e.read().decode("utf-8", errors="replace")) from e
        except (urllib.error.URLError, TimeoutError, ConnectionError) as e:
            raise McpError(f"cannot reach {self.url}: {e}") from e
        return _parse_body(content_type, body, payload.get("id"))

    def request(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        request_id = self._next_id
        self._next_id += 1
        payload: dict[str, Any] = {"jsonrpc": "2.0", "id": request_id, "method": method}
        if params is not None:
            payload["params"] = params
        message = self._post(payload)
        if message is None:
            raise McpError(f"no response to {method}")
        if "error" in message:
            raise McpError(f"{method}: {message['error']}")
        result: dict[str, Any] = message.get("result", {})
        return result

    def notify(self, method: str) -> None:
        self._post({"jsonrpc": "2.0", "method": method})

    def initialize(self) -> dict[str, Any]:
        result = self.request(
            "initialize",
            {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "fetools", "version": "0.1.0"},
            },
        )
        self.protocol_version = str(result.get("protocolVersion", PROTOCOL_VERSION))
        self.notify("notifications/initialized")
        return result

    def list_tools(self) -> list[str]:
        tools: list[dict[str, Any]] = self.request("tools/list").get("tools", [])
        return [str(t["name"]) for t in tools]

    def call(self, name: str, arguments: dict[str, Any] | None = None) -> ToolResult:
        result = self.request("tools/call", {"name": name, "arguments": arguments or {}})
        return ToolResult(
            content=list(result.get("content", [])), is_error=bool(result.get("isError", False))
        )

    def call_ok(self, name: str, arguments: dict[str, Any] | None = None) -> ToolResult:
        result = self.call(name, arguments)
        if result.is_error:
            raise McpError(f"{name} failed: {result.text()}")
        return result


def connect(discovery: Discovery, timeout: float = 60.0) -> McpClient:
    client = McpClient(discovery.url, discovery.token, timeout)
    client.initialize()
    return client
