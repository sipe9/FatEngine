# FatEngine

A modern 3D game engine. Rust is used for runtime, editor and cooker code; Python is used for supporting tools (build orchestration, CI, test reporting, DCC integration, batch asset work).

**Status:** Planning (M0). See [docs/STATUS.md](docs/STATUS.md).

## Main features

- GPU-driven, bindless renderer with a visibility buffer and a render graph
- **Virtual geometry**: cluster-LOD meshes streamed on demand, rendered with hardware and software rasterization
- **Virtual texturing**: streamed texture pages driven by GPU feedback
- **Runtime global illumination** using hardware ray tracing
- Virtual shadow maps
- Streaming for large worlds, with 64-bit world coordinates
- A separate **editor** that works on intermediate data, and a **cooker** that turns that data into platform-specific runtime packages
- Win64 first. Linux, macOS and consoles follow.

## Quickstart (Win64)

Prerequisites: Visual Studio 2022 with C++ x64 tools + Windows SDK, [rustup](https://rustup.rs), [uv](https://docs.astral.sh/uv/), Git LFS.

```powershell
.\fe.cmd setup              # LFS hooks, pinned Rust toolchain, Python env; then runs doctor
.\fe.cmd run                # SampleGame, editor-standalone (editor build, uncooked data)
.\fe.cmd run --target standalone --config test   # packaged build, staged and run
.\fe.cmd package --config shipping               # stage a shipping build into Staged/
.\fe.cmd run --profiling    # Tracy zones; connect a Tracy 0.15 viewer (localhost)
.\fe.cmd test               # unit + dependency firewall + run-mode smoke tests
.\fe.cmd lint               # rustfmt, clippy, cargo-deny, ruff, pyright, LFS hygiene
.\fe.cmd ci                 # everything CI runs
```

Game arguments go after `--`, for example `.\fe.cmd run -- --frames 120`. On Linux and macOS (later), use `./fe` instead of `fe.cmd`.

**AI agents (MCP):** the repo's [.mcp.json](.mcp.json) registers the `fatengine` MCP server (`fe mcp`). In Claude Code, approve it once, then ask it to launch the game. It can build, run, play (real keyboard and mouse input), take screenshots and inspect game state. See [agent-control-mcp.md](docs/features/agent-control-mcp.md).

## Documentation

| Doc | Purpose |
|---|---|
| [docs/STATUS.md](docs/STATUS.md) | Project status, milestones, next actions, risks |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | System overview, repo layout, data flow, threading |
| [docs/DECISIONS.md](docs/DECISIONS.md) | Architecture decision log (accepted, proposed and open) |
| [docs/TESTING.md](docs/TESTING.md) | Automated testing strategy, per feature |
| [docs/features/](docs/features/README.md) | One design doc per feature |
