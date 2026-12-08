import assert from "node:assert/strict";
import { test } from "node:test";
import type { ViewportStats } from "../../../schema/ipc";
import { DEFAULT_GIZMO, DEFAULT_SHOW, DEFAULT_SNAP, gizmoOptions, SHOW_LINES, showOptions, snapLabel, statsLines, VIEW_MODES, viewMode } from "./viewportView.ts";

const stats: ViewportStats = {
  fps: 0,
  gpu_ms: 2.25,
  width: 1280,
  height: 720,
  instances: 12,
  meshes: 1,
  triangles: 1472000,
  lights: 3,
  selected_instances: 1,
  selected_triangles: 1472,
};

test("view modes are found by name; an unknown name is the lit picture", () => {
  assert.equal(viewMode("triangles").label, "Triangles");
  assert.equal(viewMode("nonsense").id, "");
  const ids = VIEW_MODES.flatMap((g) => g.modes.map((m) => m.id));
  assert.equal(new Set(ids).size, ids.length);
});

test("stats name the map, or the selection, then counts, size, GPU time and frame rate", () => {
  assert.deepEqual(statsLines(stats, [], "Sky", false), {
    title: "Sky",
    lines: ["1,472,000 tris", "12 instances", "1 mesh", "3 lights", "1280 × 720", "2.3 ms GPU", "idle"],
  });
  assert.deepEqual(statsLines({ ...stats, fps: 120, gpu_ms: null }, ["Sphere"], "Sky", true), {
    title: "Sphere",
    lines: ["1,472 tris", "1 instance", "1280 × 720", "120 fps"],
  });
  assert.equal(statsLines(stats, ["A", "B"], "Sky", true).title, "2 selected");
  assert.equal(statsLines(stats, [], "Sky", true).lines.at(-1), "0 fps");
});

test("show options keep flags and fall back to the defaults", () => {
  assert.deepEqual(showOptions(null), DEFAULT_SHOW);
  assert.deepEqual(DEFAULT_SHOW, { grid: true, bounds: true, lights: false }, "the core's defaults");
  assert.deepEqual(showOptions({ grid: false, lights: true }), { grid: false, bounds: true, lights: true });
  assert.deepEqual(showOptions({ grid: "no", bounds: 0 }), DEFAULT_SHOW);
  assert.deepEqual(
    SHOW_LINES.map((l) => l.id),
    ["grid", "bounds", "lights"],
  );
});

test("gizmo options keep known choices and fall back to the defaults", () => {
  assert.deepEqual(gizmoOptions(null), DEFAULT_GIZMO);
  assert.deepEqual(gizmoOptions({ tool: "rotate", space: "local", center: "individual" }), {
    tool: "rotate",
    space: "local",
    center: "individual",
    snap: DEFAULT_SNAP,
  });
  assert.deepEqual(gizmoOptions({ tool: "spin", space: 3 }), DEFAULT_GIZMO);
  // Snapping keeps flags and positive steps; anything else is the default.
  assert.deepEqual(gizmoOptions({ snap: { move_on: true, move_step: 1, rotate_step: -5, scale_on: "yes" } }).snap, {
    ...DEFAULT_SNAP,
    move_on: true,
    move_step: 1,
  });
});

test("snap steps read with their units", () => {
  assert.equal(snapLabel("move", 0.25), "0.25 m");
  assert.equal(snapLabel("rotate", 22.5), "22.5°");
  assert.equal(snapLabel("scale", 0.1), "0.1");
});
