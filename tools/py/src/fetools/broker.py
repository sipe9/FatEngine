"""`fe mcp`: the fe-mcp broker (D-020, docs/features/agent-control-mcp.md).

A stdio MCP server that agents register once (project `.mcp.json`). It

- builds, cooks and packages projects (`fe_build`, `fe_cook`, `fe_package`),
- launches game instances with the in-process MCP server (`fe_launch`) or attaches to instances
  started elsewhere (`fe_instances`, `fe_attach`), and stops them (`fe_stop`),
- **proxies every tool of the attached instances** (`engine_info`, `input_key`,
  `capture_screenshot`, ...) with an optional `instance` argument, so agents never deal with
  ports or tokens. `fe_game_call` reaches any instance tool by name.

stdout is the protocol channel: nothing else may write to it (child process output is
redirected to stderr, game logs go to per-instance files).
"""

import contextlib
import itertools
import json
import shutil
import tempfile
import threading
from collections.abc import Callable, Iterator
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import anyio
import anyio.to_thread
from mcp import types
from mcp.server.context import ServerRequestContext
from mcp.server.lowlevel import NotificationOptions, Server
from mcp.server.stdio import stdio_server

from fetools import __version__, cargo, cook, proc, runner, suites
from fetools.buildcfg import BuildSpec, Config, Target, parse_config, parse_target
from fetools.errors import FeError
from fetools.mcpclient import Discovery, McpClient, McpError, ToolResult
from fetools.paths import target_root
from fetools.project import Project

# Must match fe_mcp::default_discovery_file (Rust std::env::temp_dir == Python's gettempdir).
AGENTS_DIR = Path(tempfile.gettempdir()) / "FatEngine" / "agents"

INSTRUCTIONS = """\
FatEngine broker. Typical flow: fe_launch (builds as needed, starts the game with its agent \
server) -> use the game tools (engine_info, input_key, capture_screenshot, game_state, \
sync_step_mode/sync_step, ...) -> fe_stop. Game tools take an optional `instance` (see \
fe_instances); by default the most recently launched/attached instance is used. The first \
fe_launch may compile for a few minutes."""

MODES = ("editor-standalone", "packaged")
CONFIGS = [c.value for c in Config]


def _schema(properties: dict[str, Any], required: list[str] | None = None) -> dict[str, Any]:
    return {
        "type": "object",
        "properties": properties,
        "required": required or [],
        "additionalProperties": False,
    }


INSTANCE_PROP: dict[str, Any] = {
    "type": "string",
    "description": "Instance id from fe_instances (default: the current instance).",
}

BROKER_TOOLS: list[types.Tool] = [
    types.Tool(
        name="fe_build",
        description="Build the game project (editor = editor-standalone build).",
        input_schema=_schema(
            {
                "target": {"type": "string", "enum": ["editor", "standalone"], "default": "editor"},
                "config": {"type": "string", "enum": CONFIGS, "default": "development"},
            }
        ),
    ),
    types.Tool(
        name="fe_cook",
        description="Incrementally cook project content (only changed assets and dependents).",
        input_schema=_schema(
            {
                "config": {"type": "string", "enum": CONFIGS, "default": "test"},
                "force": {"type": "boolean", "default": False},
            }
        ),
    ),
    types.Tool(
        name="fe_package",
        description="Build, cook and stage a packaged build; returns the staged directory.",
        input_schema=_schema({"config": {"type": "string", "enum": CONFIGS, "default": "test"}}),
    ),
    types.Tool(
        name="fe_launch",
        description=(
            "Build (if needed) and launch the game with its agent server, then attach. "
            "editor-standalone runs the editor build on uncooked data; packaged runs a staged "
            "cooked build from an isolated copy. Returns the instance id."
        ),
        input_schema=_schema(
            {
                "mode": {"type": "string", "enum": list(MODES), "default": "editor-standalone"},
                "config": {
                    "type": "string",
                    "enum": CONFIGS,
                    "description": "Default: development (editor-standalone) or test (packaged).",
                },
                "headless": {
                    "type": "boolean",
                    "default": False,
                    "description": "No window (screenshots still work).",
                },
                "window": {
                    "type": "string",
                    "enum": ["windowed", "borderless", "hidden"],
                    "default": "windowed",
                },
                "width": {"type": "integer", "default": 1280},
                "height": {"type": "integer", "default": 720},
                "tier": {"type": "string", "enum": ["observe", "interact"], "default": "interact"},
                "record": {
                    "type": "string",
                    "description": "Record the session to this .fereplay path (replay with "
                    "`fe test replay --file`).",
                },
            }
        ),
    ),
    types.Tool(
        name="fe_instances",
        description=(
            "List attached instances and running instances that can be attached "
            "(started elsewhere with --agent)."
        ),
        input_schema=_schema({}),
    ),
    types.Tool(
        name="fe_attach",
        description="Attach to a running instance started elsewhere with --agent (by pid).",
        input_schema=_schema({"pid": {"type": "integer"}}, ["pid"]),
    ),
    types.Tool(
        name="fe_stop",
        description=(
            "Quit an instance cleanly (app_quit; killed if it does not exit). With detach_only, "
            "just forget it and leave it running."
        ),
        input_schema=_schema({"instance": INSTANCE_PROP, "detach_only": {"type": "boolean"}}),
    ),
    types.Tool(
        name="fe_game_call",
        description="Call any tool of an instance by name.",
        input_schema=_schema(
            {
                "tool": {"type": "string"},
                "arguments": {"type": "object"},
                "instance": INSTANCE_PROP,
            },
            ["tool"],
        ),
    ),
]


@dataclass
class Instance:
    id: str
    discovery: Discovery
    client: McpClient
    tools: list[dict[str, Any]]
    agent: runner.AgentProcess | None = None
    """Set when the broker launched the process."""

    def alive(self) -> bool:
        return self.agent is None or self.agent.process.poll() is None

    def describe(self) -> dict[str, Any]:
        return {
            "instance": self.id,
            "pid": self.discovery.pid,
            "project": self.discovery.project,
            "mode": self.discovery.mode,
            "tier": self.discovery.tier,
            "launched_by_broker": self.agent is not None,
        }


def proxy_tool(definition: dict[str, Any]) -> types.Tool:
    """An instance tool as offered by the broker: same schema plus an optional `instance`."""
    schema: dict[str, Any] = dict(definition.get("inputSchema") or {"type": "object"})
    properties: dict[str, Any] = dict(schema.get("properties") or {})
    properties["instance"] = INSTANCE_PROP
    schema["properties"] = properties
    schema.setdefault("type", "object")
    return types.Tool(
        name=str(definition["name"]),
        description=str(definition.get("description") or ""),
        input_schema=schema,
    )


def convert_content(result: ToolResult) -> list[types.ContentBlock]:
    content: list[types.ContentBlock] = []
    for item in result.content:
        if item.get("type") == "image":
            content.append(
                types.ImageContent(
                    type="image",
                    data=str(item["data"]),
                    mime_type=str(item.get("mimeType", "image/png")),
                )
            )
        else:
            content.append(types.TextContent(type="text", text=str(item.get("text", ""))))
    return content


@dataclass
class Broker:
    root: Path
    project: Project
    instances: dict[str, Instance] = field(default_factory=lambda: {})
    current: str | None = None
    lock: threading.Lock = field(default_factory=threading.Lock)
    scratch: Path = field(default_factory=lambda: Path(tempfile.mkdtemp(prefix="fe-mcp-")))
    _ids: Iterator[int] = field(default_factory=lambda: itertools.count(1))

    # -- instance registry ---------------------------------------------------------------

    def _register(self, discovery: Discovery, agent: runner.AgentProcess | None) -> Instance:
        client = McpClient(discovery.url, discovery.token, timeout=330.0)
        client.initialize()
        instance = Instance(
            id=f"{discovery.mode}-{next(self._ids)}",
            discovery=discovery,
            client=client,
            tools=client.list_tool_defs(),
            agent=agent,
        )
        with self.lock:
            self.instances[instance.id] = instance
            self.current = instance.id
        return instance

    def _prune(self) -> None:
        with self.lock:
            for key in [k for k, inst in self.instances.items() if not inst.alive()]:
                del self.instances[key]
                if self.current == key:
                    self.current = None
            if self.current is None and self.instances:
                self.current = next(reversed(self.instances))

    def resolve(self, instance: str | None) -> Instance:
        self._prune()
        with self.lock:
            key = instance or self.current
            if key is None:
                raise FeError("no instance attached; use fe_launch or fe_attach first")
            if key not in self.instances:
                raise FeError(f"unknown instance '{key}' (see fe_instances)")
            return self.instances[key]

    def proxied_tools(self) -> list[types.Tool]:
        self._prune()
        seen: dict[str, types.Tool] = {}
        with self.lock:
            for instance in self.instances.values():
                for definition in instance.tools:
                    seen.setdefault(str(definition["name"]), proxy_tool(definition))
        return list(seen.values())

    def discoverable(self) -> list[Discovery]:
        """Live instances in the default discovery directory that are not attached yet."""
        attached = {inst.discovery.pid for inst in self.instances.values()}
        found: list[Discovery] = []
        for path in sorted(AGENTS_DIR.glob("*.json")) if AGENTS_DIR.is_dir() else []:
            try:
                discovery = Discovery.load(path)
            except (McpError, KeyError, ValueError):
                continue
            if discovery.pid in attached:
                continue
            try:
                McpClient(discovery.url, discovery.token, timeout=2.0).initialize()
            except McpError:
                continue  # stale file of a crashed process
            found.append(discovery)
        return found

    # -- tool handlers (blocking; run in worker threads) -----------------------------------

    def build(self, args: dict[str, Any]) -> tuple[Any, bool]:
        spec = BuildSpec(
            parse_target(str(args.get("target", "editor"))),
            parse_config(str(args.get("config", "development"))),
        )
        exe = cargo.build(spec, self.project, target_root(self.root))
        return {"executable": str(exe)}, False

    def cook(self, args: dict[str, Any]) -> tuple[Any, bool]:
        spec = BuildSpec(Target.STANDALONE, parse_config(str(args.get("config", "test"))))
        result = cook.cook(self.root, self.project, spec, force=bool(args.get("force", False)))
        cooked, up_to_date, removed = result.counts
        return {
            "out_dir": str(result.out_dir),
            "cooked": result.cooked,
            "up_to_date": up_to_date,
            "removed": removed,
            "cooked_count": cooked,
            "full_cook_reason": result.full_cook_reason,
        }, False

    def package(self, args: dict[str, Any]) -> tuple[Any, bool]:
        ctx = suites.Context(self.root, self.project)
        staged, _ = suites.package_build(ctx, parse_config(str(args.get("config", "test"))))
        return {"staged": str(staged)}, False

    def launch(self, args: dict[str, Any]) -> tuple[Any, bool]:
        mode = str(args.get("mode", "editor-standalone"))
        if mode not in MODES:
            raise FeError(f"unknown mode '{mode}'")
        run_dir = Path(tempfile.mkdtemp(prefix="run-", dir=self.scratch))
        if mode == "editor-standalone":
            spec = BuildSpec(Target.EDITOR, parse_config(str(args.get("config", "development"))))
            exe = cargo.build(spec, self.project, target_root(self.root))
            cwd = run_dir
        else:
            ctx = suites.Context(self.root, self.project)
            staged, exe_name = suites.package_build(
                ctx, parse_config(str(args.get("config", "test")))
            )
            # Run an isolated copy: re-packaging must not collide with a running executable.
            cwd = runner.isolated_copy(staged, run_dir)
            exe = cwd / exe_name

        game_args = [
            "--width",
            str(args.get("width", 1280)),
            "--height",
            str(args.get("height", 720)),
        ]
        game_args += ["--agent-tier", str(args.get("tier", "interact"))]
        if args.get("record"):
            game_args += ["--record", str(Path(str(args["record"])).resolve())]
        if args.get("headless", False):
            game_args.append("--headless")
        else:
            game_args += ["--window", str(args.get("window", "windowed"))]

        agent = runner.launch_agent(
            exe,
            game_args,
            cwd=cwd,
            discovery_path=run_dir / "agent.json",
            log_path=run_dir / "game.log",
        )
        try:
            instance = self._register(agent.discovery, agent)
        except FeError:
            agent.kill()
            raise
        return {**instance.describe(), "tools": [t["name"] for t in instance.tools]}, True

    def list_instances(self, _args: dict[str, Any]) -> tuple[Any, bool]:
        self._prune()
        with self.lock:
            attached = [i.describe() for i in self.instances.values()]
            current = self.current
        available = [
            {"pid": d.pid, "project": d.project, "mode": d.mode, "tier": d.tier}
            for d in self.discoverable()
        ]
        return {"current": current, "attached": attached, "available": available}, False

    def attach(self, args: dict[str, Any]) -> tuple[Any, bool]:
        pid = int(args["pid"])
        for discovery in self.discoverable():
            if discovery.pid == pid:
                return self._register(discovery, None).describe(), True
        raise FeError(f"no attachable instance with pid {pid} (see fe_instances)")

    def stop(self, args: dict[str, Any]) -> tuple[Any, bool]:
        instance = self.resolve(args.get("instance"))
        if not args.get("detach_only"):
            # Already gone or not allowed (observe tier): killed below if it is ours.
            with contextlib.suppress(McpError):
                instance.client.call("app_quit")
            if instance.agent is not None:
                try:
                    instance.agent.wait(15)
                except FeError:
                    instance.agent.kill()
        with self.lock:
            self.instances.pop(instance.id, None)
            if self.current == instance.id:
                self.current = next(reversed(self.instances), None)
        return {"stopped": instance.id, "detached_only": bool(args.get("detach_only"))}, True

    def game_call(self, args: dict[str, Any]) -> ToolResult:
        instance = self.resolve(args.get("instance"))
        arguments: dict[str, Any] = dict(args.get("arguments") or {})
        return instance.client.call(str(args["tool"]), arguments)

    def call_proxied(self, name: str, args: dict[str, Any]) -> ToolResult:
        instance_id = args.pop("instance", None)
        instance = self.resolve(instance_id)
        return instance.client.call(name, args)

    def shutdown(self) -> None:
        with self.lock:
            launched = [i for i in self.instances.values() if i.agent is not None]
            self.instances.clear()
        for instance in launched:
            try:
                instance.client.call("app_quit")
                if instance.agent is not None:
                    instance.agent.wait(10)
            except FeError:
                if instance.agent is not None:
                    instance.agent.kill()
        shutil.rmtree(self.scratch, ignore_errors=True)

    def handlers(self) -> dict[str, Callable[[dict[str, Any]], tuple[Any, bool]]]:
        return {
            "fe_build": self.build,
            "fe_cook": self.cook,
            "fe_package": self.package,
            "fe_launch": self.launch,
            "fe_instances": self.list_instances,
            "fe_attach": self.attach,
            "fe_stop": self.stop,
        }


def _text(value: Any) -> list[types.ContentBlock]:
    return [types.TextContent(type="text", text=json.dumps(value, indent=2))]


def make_server(broker: Broker) -> Server[Any]:
    handlers = broker.handlers()

    async def list_tools(
        _ctx: ServerRequestContext[Any], _params: types.PaginatedRequestParams | None
    ) -> types.ListToolsResult:
        proxied = await anyio.to_thread.run_sync(broker.proxied_tools)
        return types.ListToolsResult(tools=[*BROKER_TOOLS, *proxied])

    async def call_tool(
        ctx: ServerRequestContext[Any], params: types.CallToolRequestParams
    ) -> types.CallToolResult:
        name = params.name
        args: dict[str, Any] = dict(params.arguments or {})
        try:
            if name in handlers:
                handler = handlers[name]
                value, changed = await anyio.to_thread.run_sync(lambda: handler(args))
                if changed:
                    await ctx.session.send_tool_list_changed()
                return types.CallToolResult(content=_text(value), is_error=False)
            if name == "fe_game_call":
                result = await anyio.to_thread.run_sync(lambda: broker.game_call(args))
            else:
                result = await anyio.to_thread.run_sync(lambda: broker.call_proxied(name, args))
            return types.CallToolResult(content=convert_content(result), is_error=result.is_error)
        except FeError as e:
            return types.CallToolResult(
                content=[types.TextContent(type="text", text=str(e))], is_error=True
            )

    return Server(
        "fe-mcp",
        version=__version__,
        instructions=INSTRUCTIONS,
        on_list_tools=list_tools,
        on_call_tool=call_tool,
    )


def main(root: Path, project: Project) -> int:
    proc.settings.stdout_to_stderr = True
    broker = Broker(root, project)
    server = make_server(broker)

    async def serve() -> None:
        async with stdio_server() as (read, write):
            options = server.create_initialization_options(NotificationOptions(tools_changed=True))
            await server.run(read, write, options)

    try:
        anyio.run(serve)
    finally:
        broker.shutdown()
    return 0
