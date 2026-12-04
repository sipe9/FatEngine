import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { type Json } from "./controls.ts";
import { quaternionFromDegrees } from "../kit/rotation.ts";
import {
  groupOf,
  merge,
  mergeDegrees,
  modeOf,
  nextSelection,
  pointerKeys,
  setAxisOnAll,
  setDegreeOnAll,
  setOnAll,
  typeAt,
  valueAt,
} from "./multi.ts";
import type { FieldDef, Schema, StructDef } from "./schema.ts";

const schema: Schema = JSON.parse(readFileSync(join(import.meta.dirname, "../../../schema/assets.schema.json"), "utf8"));
const map = schema.types.MapSource as StructDef;
const light = (i: number) => `/settings/lighting/lights/${i}`;
const field = (type: string, name: string) =>
  (schema.types[type] as StructDef).fields.find((f) => f.name === name) as FieldDef;

test("pointers split into keys and find values", () => {
  assert.deepEqual(pointerKeys(""), []);
  assert.deepEqual(pointerKeys("/a~1b/c~0d/0"), ["a/b", "c~d", "0"]);
  const doc: Json = { settings: { lights: [{ lumens: 5 }] } };
  assert.equal(valueAt(doc, "/settings/lights/0/lumens"), 5);
  assert.equal(valueAt(doc, "/settings/lights/3/lumens"), undefined);
});

test("the schema type at a path goes through structs, options, lists and maps", () => {
  assert.deepEqual(typeAt(schema, map, light(0)), { kind: "named", name: "LightSource" });
  assert.deepEqual(typeAt(schema, map, `${light(2)}/spot`), { kind: "named", name: "SpotSource" });
  assert.deepEqual(typeAt(schema, map, "/settings/scenes/1"), { kind: "named", name: "ScenePlacementSource" });
  assert.equal(typeAt(schema, map, "/settings/clear_color/0")?.kind, "float");
  assert.equal(typeAt(schema, map, "/nonsense/0"), undefined);
});

test("a selection is a group to edit when its items share a struct type", () => {
  assert.equal(groupOf(schema, map, [light(0)]), null);
  const same = groupOf(schema, map, [light(0), light(1)]);
  assert.equal(same?.kind, "same");
  assert.equal(same?.kind === "same" && same.name, "LightSource");
  assert.deepEqual(groupOf(schema, map, [light(0), "/settings/scenes/0"]), {
    kind: "mixed",
    names: ["LightSource", "ScenePlacementSource"],
  });
  assert.deepEqual(groupOf(schema, map, [light(0), "/settings/clear_color"]), { kind: "mixed", names: ["?", "LightSource"] });
});

test("fields merge to one value, or mixed, per axis for numbers", () => {
  const lumens = field("LightSource", "lumens");
  assert.deepEqual(merge(lumens, [{ lumens: 800 }, { lumens: 800 }]), { values: [800, 800], value: 800, mixed: false });
  assert.deepEqual(merge(lumens, [{ lumens: 800 }, { lumens: 1200 }]), { values: [800, 1200], value: 800, mixed: true });
  const position = field("LightSource", "position");
  assert.deepEqual(merge(position, [{ position: [1, 2, 3] }, { position: [1, 5, 3] }]), {
    values: [
      [1, 2, 3],
      [1, 5, 3],
    ],
    value: [1, 2, 3],
    mixed: true,
    axes: [false, true, false],
  });
  // A missing field reads as its default: white and unset-but-white agree.
  const color = field("LightSource", "color");
  assert.deepEqual(merge(color, [{}, { color: [1, 1, 1] }]).mixed, false);
});

test("an edit sets the field, or one axis of it keeping the others, on every object", () => {
  assert.deepEqual(setOnAll(3, [light(0), light(1)], "lumens", 900), [
    { doc: 3, path: `${light(0)}/lumens`, value: 900 },
    { doc: 3, path: `${light(1)}/lumens`, value: 900 },
  ]);
  const position = field("LightSource", "position");
  const merged = merge(position, [{ position: [1, 2, 3] }, { position: [4, 5, 6] }]);
  assert.deepEqual(setAxisOnAll(3, [light(0), light(1)], "position", merged, 1, 0), [
    { doc: 3, path: `${light(0)}/position`, value: [1, 0, 3] },
    { doc: 3, path: `${light(1)}/position`, value: [4, 0, 6] },
  ]);
});

test("rotations merge and edit by degrees, per axis", () => {
  const rotation = field("SceneNode", "rotation");
  const a = quaternionFromDegrees([0, 90, 0]);
  const b = quaternionFromDegrees([30, 90, 0]);
  const merged = merge(rotation, [{ rotation: a }, { rotation: b }]);
  const { degrees, axes } = mergeDegrees(merged);
  assert.deepEqual(axes, [true, false, false]);
  assert.ok(Math.abs((degrees[1] ?? 0) - 90) < 1e-6);
  const [ea, eb] = setDegreeOnAll(1, ["/nodes/0", "/nodes/1"], "rotation", merged, 1, 45);
  const near = (q: unknown, want: number[]) =>
    (q as number[]).every((v, i) => Math.abs(v - (want[i] ?? 0)) < 1e-9);
  assert.ok(near(ea?.value, quaternionFromDegrees([0, 45, 0])), "the first keeps its X of 0");
  assert.ok(near(eb?.value, quaternionFromDegrees([30, 45, 0])), "the second keeps its X of 30");
});

test("clicks select one, toggle one, or the run of siblings from the primary", () => {
  assert.deepEqual(nextSelection([light(0)], light(2), "single"), [light(2)]);
  assert.deepEqual(nextSelection([light(0)], light(2), "toggle"), [light(0), light(2)]);
  assert.deepEqual(nextSelection([light(0), light(2)], light(0), "toggle"), [light(2)]);
  assert.deepEqual(nextSelection([light(1)], light(3), "range"), [light(1), light(2), light(3)]);
  assert.deepEqual(nextSelection([light(3)], light(1), "range"), [light(3), light(2), light(1)]);
  // Not siblings: a range acts as a single click.
  assert.deepEqual(nextSelection([light(1)], "/settings/scenes/0", "range"), ["/settings/scenes/0"]);
  assert.deepEqual(nextSelection([], light(1), "range"), [light(1)]);
  assert.equal(modeOf({ ctrlKey: true, metaKey: false, shiftKey: false }), "toggle");
  assert.equal(modeOf({ ctrlKey: false, metaKey: false, shiftKey: true }), "range");
  assert.equal(modeOf({ ctrlKey: false, metaKey: false, shiftKey: false }), "single");
});
