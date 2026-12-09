import assert from "node:assert/strict";
import { test } from "node:test";
import type { StackPreviews } from "../../../schema/ipc";
import type { Json } from "./controls.ts";
import { layersOf, moveLayer, resultOf, stackRows } from "./stack.ts";

const material: Json = {
  format: "fe.material",
  layers: [
    { name: "Rust", source: { type: "fill" }, opacity: 0.9, mask: [{ type: "noise" }, { type: "noise" }] },
    { name: "", source: { type: "material", material: "x" } },
  ],
};

const previews = (n: number): StackPreviews => ({
  base: "base",
  layers: Array.from({ length: n }, (_, i) => ({ source: `s${i}`, mask: `m${i}`, after: `a${i}` })),
});

test("rows read top layer first, with the base last", () => {
  const rows = stackRows(material, previews(2));
  assert.deepEqual(
    rows.map((r) => [r.index, r.name, r.source, r.opacity, r.masks]),
    [
      [1, "Layer 1", "material", 100, 0],
      [0, "Rust", "fill", 90, 2],
      [null, "Base", "", null, 0],
    ],
  );
  assert.equal(rows[0]?.previews?.after, "a1");
  assert.equal(resultOf(previews(2)), "a1");
  assert.equal(resultOf(previews(0)), "base");
});

test("thumbnails for another number of layers are not used", () => {
  assert.ok(stackRows(material, previews(3)).every((r) => r.previews === null));
  assert.ok(stackRows(material, null).every((r) => r.previews === null));
});

test("a material without a list of layers has only its base", () => {
  assert.deepEqual(layersOf({ format: "fe.material" }), []);
  assert.deepEqual(stackRows({ layers: "no" }, null).map((r) => r.name), ["Base"]);
});

test("layers move one place within the stack", () => {
  const layers: Json[] = ["a", "b", "c"];
  assert.deepEqual(moveLayer(layers, 0, 1), ["b", "a", "c"]);
  assert.deepEqual(moveLayer(layers, 2, -1), ["a", "c", "b"]);
  assert.equal(moveLayer(layers, 2, 1), null);
  assert.equal(moveLayer(layers, 0, -1), null);
  assert.equal(moveLayer(layers, 5, -1), null);
  assert.deepEqual(layers, ["a", "b", "c"], "the input is left alone");
});
