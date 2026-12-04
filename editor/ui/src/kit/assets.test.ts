import assert from "node:assert/strict";
import { test } from "node:test";
import { asGuid, assetLabel, filterAssets, resolveAsset } from "./assets.ts";

const helmet = { guid: "084da671-a653-4c51-83c4-0bc9ee3befb7", name: "Meshes/Helmet/Helmet.fmesh" };
const suit = { guid: "dcc53c6e-743c-4a2b-87ec-c55fb46ee6f2", name: "Meshes/Suit.fmesh" };
const stage = { guid: "c9927df0-d737-4b3e-8682-217e9368e021", name: "Stage.fmesh" };

test("an asset reads as its file name, its folder after it", () => {
  assert.deepEqual(assetLabel(helmet.name), { label: "Helmet", folder: "Meshes/Helmet" });
  assert.deepEqual(assetLabel(stage.name), { label: "Stage", folder: "" });
  assert.deepEqual(assetLabel(".hidden"), { label: ".hidden", folder: "" });
});

test("the list keeps names holding every word, sorted by name", () => {
  const all = [stage, suit, helmet];
  assert.deepEqual(filterAssets(all, ""), [helmet, suit, stage]);
  assert.deepEqual(filterAssets(all, "  MESHES  hel "), [helmet]);
  assert.deepEqual(filterAssets(all, "suit helmet"), []);
});

test("a pasted GUID is recognised, anything else is not", () => {
  assert.equal(asGuid(" 084DA671-A653-4C51-83C4-0BC9EE3BEFB7 "), helmet.guid);
  assert.equal(asGuid("084da671a6534c5183c40bc9ee3befb7"), null);
  assert.equal(asGuid("helmet"), null);
});

test("a reference resolves to its asset, nothing, a missing asset, or (while listing) its GUID", () => {
  assert.deepEqual(resolveAsset(helmet.guid.toUpperCase(), [suit, helmet]), { kind: "asset", choice: helmet });
  assert.deepEqual(resolveAsset("", [helmet]), { kind: "none" });
  assert.deepEqual(resolveAsset("00000000-0000-0000-0000-000000000000", [helmet]), { kind: "none" });
  assert.deepEqual(resolveAsset(suit.guid, [helmet]), { kind: "missing", guid: suit.guid });
  assert.deepEqual(resolveAsset(suit.guid, null), { kind: "unknown", guid: suit.guid });
});
