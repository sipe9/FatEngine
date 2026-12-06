import assert from "node:assert/strict";
import { test } from "node:test";
import { docOfPanel, docPanelId, isMap, LAYOUT_KEY, loadLayout, reconcile } from "./layout.ts";

test("document panels are named by document id", () => {
  assert.equal(docPanelId(7), "doc:7");
  assert.equal(docOfPanel("doc:7"), 7);
  assert.equal(docOfPanel("content"), null);
  assert.equal(docOfPanel("doc:x"), null);
});

test("the dock follows the core's open documents", () => {
  const fixed = ["viewport", "outliner", "details", "content", "log"];
  assert.deepEqual(reconcile(fixed, [1, 2]), { add: [1, 2], remove: [], addFixed: [] });
  assert.deepEqual(reconcile([...fixed, "doc:1", "doc:2"], [2]), { add: [], remove: ["doc:1"], addFixed: [] });
  assert.ok(isMap("Maps/Boot.fmap") && isMap("A.FMAP") && !isMap("Imported/Helmet.fscene"));
});

test("a restored layout loses documents the core no longer has and regains missing fixed panels", () => {
  // After an editor restart the saved layout names documents of the last session.
  assert.deepEqual(reconcile(["doc:4", "log", "stale-panel"], [1]), {
    add: [1],
    remove: ["doc:4", "stale-panel"],
    addFixed: ["viewport", "outliner", "details", "content"],
  });
});

test("a saved layout that does not parse counts as none", () => {
  const storage = (value: string | null) => ({ getItem: (key: string) => (key === LAYOUT_KEY ? value : null) });
  assert.equal(loadLayout(storage(null)), null);
  assert.equal(loadLayout(storage("{not json")), null);
  assert.deepEqual(loadLayout(storage('{"grid":1}')), { grid: 1 });
});
