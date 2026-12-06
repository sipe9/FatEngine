import assert from "node:assert/strict";
import { test } from "node:test";
import type { ViewportStats } from "../../../schema/ipc";
import { statsLines, VIEW_MODES, viewMode } from "./viewportView.ts";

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
