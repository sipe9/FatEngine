# Feature Design Docs

Each feature has one doc. Keep the doc up to date as the design changes, and track status in [../STATUS.md](../STATUS.md). The automated tests for each feature are described in [../TESTING.md](../TESTING.md).

## Index

| Layer | Feature |
|---|---|
| Foundation | [Core](core.md) · [Platform](platform.md) · [Python tooling](python-tooling.md) · [Build targets, run modes & packaging](build-targets.md) · [Automation & agent control (MCP)](agent-control-mcp.md) |
| Graphics foundation | [RHI](rhi.md) · [Shader pipeline](shader-pipeline.md) · [Renderer](renderer.md) · [Materials](materials.md) · [Ground-truth validation (reference renderers)](reference-validation.md) · [Automated GPU frame capture](gpu-capture.md) |
| Content | [Asset pipeline](asset-pipeline.md) · [Runtime I/O & packaging](runtime-io-and-packaging.md) |
| Advanced rendering | [Virtual geometry](virtual-geometry.md) · [Virtual texturing](virtual-texturing.md) · [Lighting & shadows](lighting-and-shadows.md) · [Global illumination](global-illumination.md) |
| World | [World streaming & large worlds](world-streaming.md) · [Terrain](terrain.md) |
| Authoring | [Editor](editor.md) |
| Gameplay | [Gameplay framework](gameplay-framework.md) · [Physics](physics.md) · [Animation](animation.md) · [Audio](audio.md) · [Networking & replication](networking.md) |

## Template for new feature docs

```markdown
# <Feature name>

| | |
|---|---|
| **Status** | Not started / Design / In progress / Done |
| **Milestone** | Mx |
| **Crates** | fe_xxx |
| **Depends on** | ... |
| **Tests** | [TESTING.md#<anchor>](../TESTING.md#...) |

## Goals
## Non-goals (for now)
## Design
## Platform notes
## Networking & replication
<!-- Required. How does this feature follow rules N1–N11 in networking.md?
     Simulation vs presentation? Component classification? Server build impact? -->
## Agent control & testability
<!-- Required. Which MCP tools / state queries does this feature expose? -->
## Work breakdown
## Open questions
```

**Every new feature doc must fill in the "Networking & replication" and "Agent control & testability" sections**, even when the answer is "presentation only, no replicated state". This keeps D-020 and D-021 in front of everyone. Existing docs get these sections when their implementation starts.
