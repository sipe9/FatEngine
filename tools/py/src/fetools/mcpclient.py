"""Minimal MCP clients (stdlib only), used by `fe test` to drive game instances (Streamable HTTP)
and the `fe-mcp` broker (stdio) exactly as agents do (D-020)."""

import base64
import json
import queue
import subprocess
import threading
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from fetools.errors import FeError
from fetools.tomlutil import table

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
        try:
            data = table(json.loads(path.read_text(encoding="utf-8")))
        except (OSError, ValueError) as e:
            raise McpError(f"cannot read discovery file {path}: {e}") from e
        if data is None or data.get("format") != "fe.agent":
            raise McpError(f"{path} is not an fe.agent discovery file")
        try:
            return Discovery(
                url=str(data["url"]),
                token=str(data["token"]),
                pid=int(str(data["pid"])),
                project=str(data["project"]),
                mode=str(data["mode"]),
                tier=str(data["tier"]),
            )
        except (KeyError, ValueError) as e:
            raise McpError(f"incomplete discovery file {path}: {e}") from e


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


class _Protocol:
    """JSON-RPC/MCP request layer shared by the transports."""

    protocol_version: str | None = None

    def __init__(self) -> None:
        self._next_id = 1

    def _send(self, payload: dict[str, Any]) -> dict[str, Any] | None:
        raise NotImplementedError

    def request(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        request_id = self._next_id
        self._next_id += 1
        payload: dict[str, Any] = {"jsonrpc": "2.0", "id": request_id, "method": method}
        if params is not None:
            payload["params"] = params
        message = self._send(payload)
        if message is None:
            raise McpError(f"no response to {method}")
        if "error" in message:
            raise McpError(f"{method}: {message['error']}")
        result: dict[str, Any] = message.get("result", {})
        return result

    def notify(self, method: str) -> None:
        self._send({"jsonrpc": "2.0", "method": method})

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

    def list_tool_defs(self) -> list[dict[str, Any]]:
        tools: list[dict[str, Any]] = self.request("tools/list").get("tools", [])
        return tools

    def list_tools(self) -> list[str]:
        return [str(t["name"]) for t in self.list_tool_defs()]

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


@dataclass
class McpClient(_Protocol):
    """Streamable HTTP transport (game instances)."""

    url: str
    token: str | None
    timeout: float = 60.0
    session_id: str | None = None
    protocol_version: str | None = None
    _next_id: int = field(default=1)

    def _send(self, payload: dict[str, Any]) -> dict[str, Any] | None:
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
            what = payload.get("method", "request")
            if what == "tools/call":
                what = f"tools/call {payload.get('params', {}).get('name')}"
            raise McpError(f"cannot reach {self.url} ({what}): {e}") from e
        return _parse_body(content_type, body, payload.get("id"))


class StdioMcpClient(_Protocol):
    """stdio transport: newline-delimited JSON-RPC with a child process (the `fe-mcp` broker)."""

    def __init__(self, cmd: list[str], *, cwd: Path, timeout: float = 600.0) -> None:
        super().__init__()
        self.timeout = timeout
        self.notifications: list[dict[str, Any]] = []
        self.process = subprocess.Popen(
            cmd,
            cwd=cwd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            encoding="utf-8",
        )
        self._messages: queue.Queue[dict[str, Any] | None] = queue.Queue()
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self) -> None:
        assert self.process.stdout is not None
        for raw in self.process.stdout:
            line = raw.strip()
            if line:
                try:
                    self._messages.put(json.loads(line))
                except ValueError:
                    self._messages.put({"invalid_line": line})
        self._messages.put(None)

    def _send(self, payload: dict[str, Any]) -> dict[str, Any] | None:
        assert self.process.stdin is not None
        try:
            self.process.stdin.write(json.dumps(payload) + "\n")
            self.process.stdin.flush()
        except OSError as e:
            raise McpError(f"broker stdin closed: {e}") from e
        want = payload.get("id")
        if want is None:
            return None
        while True:
            try:
                message = self._messages.get(timeout=self.timeout)
            except queue.Empty:
                raise McpError(
                    f"no reply to {payload.get('method')} within {self.timeout}s"
                ) from None
            if message is None:
                raise McpError("broker exited")
            if "invalid_line" in message:
                raise McpError(f"broker wrote a non-JSON line to stdout: {message['invalid_line']}")
            if message.get("id") == want and ("result" in message or "error" in message):
                return message
            self.notifications.append(message)

    def close(self, timeout: float = 30.0) -> int:
        if self.process.stdin is not None:
            self.process.stdin.close()
        try:
            return self.process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.process.kill()
            return self.process.wait()


def connect(discovery: Discovery, timeout: float = 60.0) -> McpClient:
    client = McpClient(discovery.url, discovery.token, timeout)
    client.initialize()
    return client
