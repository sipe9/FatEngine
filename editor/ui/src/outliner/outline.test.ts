import assert from "node:assert/strict";
import { test } from "node:test";
import type { Json } from "../inspector/controls.ts";
import { addFolder, addLight, addPlacement, copyEntities, deleteEntities, deleteFolder, duplicateEntities, pasteEntities, moveToFolder, rename, renameFolder, setHidden } from "./edits.ts";
import { entitiesIn, freshFolder, MAP_FOCUS, outlineOf, visibleRows } from "./outline.ts";

const HELMET = "084da671-a653-4c51-83c4-0bc9ee3befb7";
const STAGE = "c9927df0-d737-4b3e-8682-217e9368e021";

const map: Json = {
  format: "fe.map",
  name: "LocalShadows",
  settings: {
    clear_color: [0, 0, 0],
    scenes: [{ scene: STAGE }, { scene: HELMET, editor: { name: "Hero helmet", folder: "Props", locked: true } }, { scene: "00000000-0000-4000-8000-000000000000" }],
    lighting: {
      lights: [{ lumens: 1, spot: { direction: [0, -1, 0] } }, { lumens: 2, editor: { folder: "Props/Lamps", hidden: true } }, { lumens: 3, spot: {} }],
      light_field: { count: 4 },
      gi: {},
    },
  },
  editor: { folders: ["Empty"] },
};
const names = new Map([
  [STAGE, "Stage"],
  [HELMET, "Helmet"],
]);
const sceneName = (g: string) => names.get(g);

const rows = (tree: ReturnType<typeof outlineOf>) =>
  visibleRows(tree, new Set()).map(({ node, depth }) => [depth, node.label, node.path ?? null, node.note ?? null]);

test("a map's tree: System, the map's folders, entities in their folders, lights numbered by kind", () => {
  const tree = outlineOf(map, "LocalShadows.fmap", sceneName);
  assert.equal(tree.label, "Map");
  assert.equal(tree.note, "LocalShadows");
  // The map's own row shows its settings, not its placements and lights.
  assert.deepEqual(tree.focus, MAP_FOCUS);
  assert.deepEqual(MAP_FOCUS, { kind: "all", summarized: ["/settings/scenes", "/settings/lighting/lights"] });
  assert.deepEqual(rows(tree), [
    [0, "Map", null, "LocalShadows"],
    [1, "System", null, null],
    [2, "Sun", null, null],
    [2, "Sky", null, null],
    [2, "Exposure", null, null],
    [2, "Global illumination", null, null],
    [2, "Light field", null, null],
    [1, "Empty", null, null],
    [1, "Props", null, null],
    [2, "Lamps", null, null],
    [3, "Point light 1", "/settings/lighting/lights/1", null],
    [2, "Hero helmet", "/settings/scenes/1", null],
    [1, "Stage", "/settings/scenes/0", null],
    [1, "Scene", "/settings/scenes/2", null],
    [1, "Spot light 1", "/settings/lighting/lights/0", null],
    [1, "Spot light 2", "/settings/lighting/lights/2", null],
  ]);
  const props = tree.children?.find((n) => n.key === "folder:Props");
  assert.equal(props?.folder, "Props");
  // One of two inside is locked, one hidden: both mixed.
  assert.deepEqual([props?.hidden, props?.locked], ["mixed", "mixed"]);
  assert.deepEqual(props === undefined ? [] : entitiesIn(props), ["/settings/lighting/lights/1", "/settings/scenes/1"]);
  const sun = tree.children?.[0]?.children?.[0];
  assert.deepEqual(sun?.focus, { kind: "category", path: "/settings/lighting", category: "Sun" });
});

test("filters leave groups out; a search keeps matches and the folders holding them", () => {
  const lightsOnly = outlineOf(map, "x", sceneName, { hidden: new Set(["scenes", "system"]) });
  assert.deepEqual(
    rows(lightsOnly).map((r) => r[1]),
    ["Map", "Empty", "Props", "Lamps", "Point light 1", "Spot light 1", "Spot light 2"],
  );
  const searched = outlineOf(map, "x", sceneName, { search: "HELM" });
  assert.deepEqual(
    rows(searched).map((r) => r[1]),
    ["Map", "Props", "Hero helmet"],
  );
  assert.deepEqual(
    rows(outlineOf(map, "x", sceneName, { search: "sky" })).map((r) => r[1]),
    ["Map", "System", "Sky"],
  );
});

test("a bare map: the file name beside Map, GI off; collapsed rows hide their children", () => {
  const bare: Json = { settings: { clear_color: [0, 0, 0], instance_field: { count: 9 } } };
  const tree = outlineOf(bare, "Boot.fmap", () => undefined);
  assert.equal(tree.note, "Boot.fmap");
  assert.deepEqual(
    visibleRows(tree, new Set()).map(({ node }) => [node.label, node.note ?? null]),
    [
      ["Map", "Boot.fmap"],
      ["System", null],
      ["Sun", null],
      ["Sky", null],
      ["Exposure", null],
      ["Global illumination", "off"],
      ["Instance field", null],
    ],
  );
  assert.deepEqual(
    visibleRows(tree, new Set(["system"])).map(({ node }) => node.label),
    ["Map", "System"],
  );
  // Not a map at all: still a root to select.
  assert.equal(outlineOf(null, "X.fmap", () => undefined).children?.length, 1);
});

test("editor sections: set, kept tidy and in canonical order", () => {
  assert.deepEqual(setHidden(map, ["/settings/scenes/0", "/settings/scenes/1"], true), [
    { op: "insert", path: "/settings/scenes/0/editor", value: { hidden: true } },
    { op: "replace", path: "/settings/scenes/1/editor", value: { name: "Hero helmet", folder: "Props", hidden: true, locked: true } },
  ]);
  assert.deepEqual(setHidden(map, ["/settings/lighting/lights/1"], false), [
    { op: "replace", path: "/settings/lighting/lights/1/editor", value: { folder: "Props/Lamps" } },
  ]);
  // An empty name goes back to the default one.
  assert.deepEqual(rename(map, "/settings/scenes/1", " "), [
    { op: "replace", path: "/settings/scenes/1/editor", value: { folder: "Props", locked: true } },
  ]);
  assert.deepEqual(moveToFolder(map, ["/settings/scenes/1"], ""), [
    { op: "replace", path: "/settings/scenes/1/editor", value: { name: "Hero helmet", locked: true } },
  ]);
  // Nothing left: the section goes.
  assert.deepEqual(moveToFolder({ settings: { scenes: [{ scene: STAGE, editor: { folder: "A" } }] } }, ["/settings/scenes/0"], ""), [
    { op: "remove", path: "/settings/scenes/0/editor" },
  ]);
});

test("folders: add, rename with what is inside, delete moving it to the parent", () => {
  assert.equal(freshFolder(["New Folder", "Props/New Folder"], "Props"), "Props/New Folder 2");
  assert.deepEqual(addFolder(map, "Props/Chairs"), [
    { op: "replace", path: "/editor", value: { folders: ["Empty", "Props", "Props/Chairs", "Props/Lamps"] } },
  ]);
  assert.deepEqual(addFolder({ settings: {} }, "A"), [{ op: "insert", path: "/editor", value: { folders: ["A"] } }]);
  assert.deepEqual(renameFolder(map, "Props", "Set"), [
    { op: "replace", path: "/editor", value: { folders: ["Empty", "Set", "Set/Lamps"] } },
    { op: "replace", path: "/settings/scenes/1/editor", value: { name: "Hero helmet", folder: "Set", locked: true } },
    { op: "replace", path: "/settings/lighting/lights/1/editor", value: { folder: "Set/Lamps", hidden: true } },
  ]);
  assert.deepEqual(renameFolder(map, "Props", "Props/Inside"), [], "not into itself");
  assert.deepEqual(deleteFolder(map, "Props"), [
    { op: "replace", path: "/editor", value: { folders: ["Empty"] } },
    { op: "replace", path: "/settings/scenes/1/editor", value: { name: "Hero helmet", locked: true } },
    { op: "replace", path: "/settings/lighting/lights/1/editor", value: { hidden: true } },
  ]);
});

test("entities: delete from the end, duplicate after the last, add creating what is missing", () => {
  assert.deepEqual(deleteEntities(["/settings/scenes/0", "/settings/lighting/lights/0", "/settings/scenes/2"]), [
    { op: "remove", path: "/settings/lighting/lights/0" },
    { op: "remove", path: "/settings/scenes/2" },
    { op: "remove", path: "/settings/scenes/0" },
  ]);
  const dup = duplicateEntities(map, ["/settings/scenes/1", "/settings/lighting/lights/0", "/settings/scenes/0"]);
  assert.deepEqual(dup.added, ["/settings/scenes/3", "/settings/lighting/lights/3", "/settings/scenes/4"]);
  assert.equal(dup.ops[0]?.op, "insert");
  const bare: Json = { settings: { clear_color: [0, 0, 0] } };
  assert.deepEqual(addLight(bare, true, "Lamps"), {
    ops: [
      {
        op: "insert",
        path: "/settings/lighting",
        value: {
          lights: [
            {
              position: [0, 2, 0],
              lumens: 800,
              color: [1, 1, 1],
              range: 0,
              spot: { direction: [0, -1, 0], inner_degrees: 20, outer_degrees: 30 },
              editor: { folder: "Lamps" },
            },
          ],
        },
      },
    ],
    added: "/settings/lighting/lights/0",
  });
  assert.equal(addPlacement(map, HELMET).added, "/settings/scenes/3");
  assert.equal(addPlacement(bare, HELMET).ops[0]?.path, "/settings/scenes");
});

test("copy and paste: copies in the selection's order, pasted after the last, folders the map lacks left out", () => {
  assert.equal(copyEntities(map, ["/settings/clear_color"]), null);
  const copied = copyEntities(map, ["/settings/scenes/1", "/settings/lighting/lights/1", "/settings/scenes/0"]);
  assert.deepEqual(copied, {
    scenes: [{ scene: HELMET, editor: { name: "Hero helmet", folder: "Props", locked: true } }, { scene: STAGE }],
    lights: [{ lumens: 2, editor: { folder: "Props/Lamps", hidden: true } }],
  });
  if (copied === null) return;
  // Into the same map: after the last of each list, folders kept.
  const same = pasteEntities(map, copied);
  assert.deepEqual(same.added, ["/settings/scenes/3", "/settings/scenes/4", "/settings/lighting/lights/3"]);
  assert.deepEqual(same.ops[0], { op: "insert", path: "/settings/scenes/3", value: copied.scenes[0] });
  // Into a map with no placements, lights or folders: the lists are made, the folders dropped.
  const bare: Json = { settings: { clear_color: [0, 0, 0] } };
  const other = pasteEntities(bare, copied);
  assert.deepEqual(other.added, ["/settings/scenes/0", "/settings/scenes/1", "/settings/lighting/lights/0"]);
  assert.deepEqual(other.ops, [
    { op: "insert", path: "/settings/scenes", value: [{ scene: HELMET, editor: { name: "Hero helmet", locked: true } }, { scene: STAGE }] },
    { op: "insert", path: "/settings/lighting", value: { lights: [{ lumens: 2, editor: { hidden: true } }] } },
  ]);
  // Pasting does not change what was copied.
  assert.deepEqual(copied.scenes[0], { scene: HELMET, editor: { name: "Hero helmet", folder: "Props", locked: true } });
});
