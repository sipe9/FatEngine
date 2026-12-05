import assert from "node:assert/strict";
import { test } from "node:test";
import type { Json } from "../inspector/controls.ts";
import { MAP_FOCUS, outlineOf, visibleRows } from "./outline.ts";

const HELMET = "084da671-a653-4c51-83c4-0bc9ee3befb7";
const STAGE = "c9927df0-d737-4b3e-8682-217e9368e021";

const map: Json = {
  format: "fe.map",
  name: "LocalShadows",
  settings: {
    clear_color: [0, 0, 0],
    scenes: [{ scene: STAGE }, { scene: HELMET }, { scene: "00000000-0000-4000-8000-000000000000" }],
    lighting: {
      lights: [{ lumens: 1, spot: { direction: [0, -1, 0] } }, { lumens: 2 }, { lumens: 3, spot: {} }],
      light_field: { count: 4 },
      gi: {},
    },
  },
};
const names = new Map([
  [STAGE, "Stage"],
  [HELMET, "Helmet"],
]);

test("a map's tree: environment, placed scenes by name, lights numbered by kind", () => {
  const tree = outlineOf(map, "LocalShadows.fmap", (g) => names.get(g));
  assert.equal(tree.label, "Map");
  assert.equal(tree.note, "LocalShadows");
  // The map's own row shows its settings, not its placements and lights.
  assert.deepEqual(tree.focus, MAP_FOCUS);
  assert.deepEqual(MAP_FOCUS, { kind: "all", summarized: ["/settings/scenes", "/settings/lighting/lights"] });
  const rows = visibleRows(tree, new Set()).map(({ node, depth }) => [depth, node.label, node.path ?? null, node.note ?? null]);
  assert.deepEqual(rows, [
    [0, "Map", null, "LocalShadows"],
    [1, "Environment", null, null],
    [2, "Sun", null, null],
    [2, "Sky", null, null],
    [2, "Exposure", null, null],
    [2, "Global illumination", null, null],
    [1, "Scenes", null, "3"],
    [2, "Stage", "/settings/scenes/0", null],
    [2, "Helmet", "/settings/scenes/1", null],
    [2, "Scene", "/settings/scenes/2", null],
    [1, "Lights", null, "4"],
    [2, "Spot light 1", "/settings/lighting/lights/0", null],
    [2, "Point light 1", "/settings/lighting/lights/1", null],
    [2, "Spot light 2", "/settings/lighting/lights/2", null],
    [2, "Light field", null, null],
  ]);
  const sun = tree.children?.[0]?.children?.[0];
  assert.deepEqual(sun?.focus, { kind: "category", path: "/settings/lighting", category: "Sun" });
  const field = tree.children?.[2]?.children?.[3];
  assert.deepEqual(field?.focus, { kind: "entry", path: "/settings/lighting/light_field" });
});

test("a bare map: the file name beside Map, GI off, no empty folders; collapsed rows hide their children", () => {
  const bare: Json = { settings: { clear_color: [0, 0, 0], instance_field: { count: 9 } } };
  const tree = outlineOf(bare, "Boot.fmap", () => undefined);
  assert.equal(tree.note, "Boot.fmap");
  assert.deepEqual(
    visibleRows(tree, new Set()).map(({ node }) => [node.label, node.note ?? null]),
    [
      ["Map", "Boot.fmap"],
      ["Environment", null],
      ["Sun", null],
      ["Sky", null],
      ["Exposure", null],
      ["Global illumination", "off"],
      ["Instance field", null],
    ],
  );
  assert.deepEqual(
    visibleRows(tree, new Set(["environment"])).map(({ node }) => node.label),
    ["Map", "Environment"],
  );
  // Not a map at all: still a root to select.
  assert.equal(outlineOf(null, "X.fmap", () => undefined).children?.length, 1);
});
