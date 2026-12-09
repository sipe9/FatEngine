import assert from "node:assert/strict";
import { test } from "node:test";
import { drawnBox, type Placeable } from "./place.ts";

/** A stand-in for a viewport hole's element: a box, and whether it is drawn. */
function hole(drawn: boolean, width = 800, height = 600, isConnected = true): Placeable {
  const box = { left: 10, top: 20, width, height };
  return { isConnected, getBoundingClientRect: () => box, checkVisibility: () => drawn };
}

test("a shown viewport is placed at its hole", () => {
  assert.deepEqual(drawnBox(hole(true)), { left: 10, top: 20, width: 800, height: 600 });
});

test("a viewport hidden under another tab keeps its box but has no place", () => {
  // dockview hides the always-rendered viewport with `visibility: hidden`; placed, it would
  // take the mouse from the document shown over it.
  assert.equal(drawnBox(hole(false)), null);
});

test("a hole without a box or out of the page has no place", () => {
  assert.equal(drawnBox(hole(true, 0, 0)), null);
  assert.equal(drawnBox(hole(true, 800, 600, false)), null);
});
