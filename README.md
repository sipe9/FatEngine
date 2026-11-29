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

## Documentation

| Doc | Purpose |
|---|---|
| [docs/STATUS.md](docs/STATUS.md) | Project status, milestones, next actions, risks |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | System overview, repo layout, data flow, threading |
| [docs/DECISIONS.md](docs/DECISIONS.md) | Architecture decision log (accepted, proposed and open) |
| [docs/TESTING.md](docs/TESTING.md) | Automated testing strategy, per feature |
| [docs/features/](docs/features/README.md) | One design doc per feature |
