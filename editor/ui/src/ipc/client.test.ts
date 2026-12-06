// The client and the mirror on their own (`node --test "editor/ui/src/**/*.test.ts"`). The mirror
// against the core is tested from Rust, which replays a whole session through it
// (`cargo test -p fe_editor_ipc`, replay.ts).

import assert from "node:assert/strict";
import { test } from "node:test";

import type { ServerMessage, Snapshot } from "../../../schema/ipc";
import { Client, IpcRequestError, PROTOCOL } from "./client.ts";
import { applyOp, parsePointer } from "./mirror.ts";

const snapshot: Snapshot = {
  documents: [{ doc: 1, file: "A.fthing", dirty: false, root: { size: 1, items: ["a"] } }],
  selection: [],
  undo: null,
  redo: null,
  commands: [],
  recovery: [],
  disk: [],
  renderer: { state: "idle" },
};

/** A client whose sent requests are collected. */
function client(): { client: Client; sent: { id: number; request: { type: string } }[] } {
  const sent: { id: number; request: { type: string } }[] = [];
  const c = new Client((text) => sent.push(JSON.parse(text)));
  return { client: c, sent };
}

function send(c: Client, message: ServerMessage): void {
  c.receive(JSON.stringify(message));
}

test("pointers follow RFC 6901", () => {
  assert.deepEqual(parsePointer(""), []);
  assert.deepEqual(parsePointer("/a~1b/c~0d/0"), ["a/b", "c~d", "0"]);
  assert.deepEqual(parsePointer("/"), [""]);
  assert.throws(() => parsePointer("a"));
});

test("ops apply as the core applies them", () => {
  const root = { b: 1, d: [10, 20], "a/b": { x: true } };
  assert.deepEqual(applyOp(root, { op: "replace", path: "/a~1b/x", value: false }), { b: 1, d: [10, 20], "a/b": { x: false } });
  assert.deepEqual(applyOp(root, { op: "replace", path: "", value: 3 }), 3);
  // Fields go where `at` says; array elements at their index, `-` appends.
  const inserted = applyOp(root, { op: "insert", path: "/c", value: 2, at: 1 });
  assert.deepEqual(Object.keys(inserted as object), ["b", "c", "d", "a/b"]);
  assert.deepEqual(applyOp(root, { op: "insert", path: "/d/0", value: 5 }), { ...root, d: [5, 10, 20] });
  assert.deepEqual(applyOp(root, { op: "insert", path: "/d/-", value: 5 }), { ...root, d: [10, 20, 5] });
  assert.deepEqual(applyOp(root, { op: "remove", path: "/d/0" }), { ...root, d: [20] });
  assert.deepEqual(Object.keys(applyOp(root, { op: "remove", path: "/b" }) as object), ["d", "a/b"]);
  // The tree is not changed in place, and untouched subtrees are shared.
  const changed = applyOp(root, { op: "replace", path: "/b", value: 9 }) as typeof root;
  assert.equal(root.b, 1);
  assert.equal(changed.d, root.d);
  // A field named __proto__ is a field, not the prototype.
  const proto = applyOp({}, { op: "insert", path: "/__proto__", value: { polluted: true } }) as object;
  assert.deepEqual(Object.keys(proto), ["__proto__"]);
  assert.equal(({} as { polluted?: boolean }).polluted, undefined);
  // What the core would refuse.
  for (const op of [
    { op: "insert", path: "/b", value: 1 },
    { op: "insert", path: "/d/3", value: 1 },
    { op: "insert", path: "/d/01", value: 1 },
    { op: "insert", path: "/d/0", value: 1, at: 0 },
    { op: "remove", path: "/d/2" },
    { op: "remove", path: "" },
    { op: "replace", path: "/nothing", value: 1 },
  ] as const) {
    assert.throws(() => applyOp(root, op), { name: "MirrorError" }, JSON.stringify(op));
  }
});

test("hello fills the mirror and events before a reply are in the state when it resolves", async () => {
  const { client: c, sent } = client();
  const hello = c.hello();
  assert.deepEqual(sent[0], { id: 1, request: { type: "hello", protocol: PROTOCOL } });
  send(c, { type: "reply", id: 1, reply: { kind: "welcome", protocol: PROTOCOL, snapshot } });
  const state = await hello;
  assert.equal(state.documents.get(1)?.file, "A.fthing");

  const seen: number[] = [];
  c.subscribe((s) => seen.push((s.documents.get(1)?.root as { size: number }).size));
  const done = c.execute("doc.set", { doc: 1, path: "/size", value: 2 }, "drag");
  assert.deepEqual(sent[1], {
    id: 2,
    request: { type: "execute", command: "doc.set", arguments: { doc: 1, path: "/size", value: 2 }, merge_key: "drag" },
  });
  send(c, {
    type: "events",
    events: [
      { event: "changed", doc: 1, ops: [{ op: "replace", path: "/size", value: 2 }] },
      { event: "dirty_changed", doc: 1, dirty: true },
      { event: "history_changed", undo: "Set Value", redo: null },
    ],
  });
  send(c, { type: "reply", id: 2, reply: { kind: "value", value: null } });
  assert.equal(await done, null);
  const s = c.state!;
  assert.deepEqual(s.documents.get(1)?.root, { size: 2, items: ["a"] });
  assert.equal(s.documents.get(1)?.dirty, true);
  assert.equal(s.undo, "Set Value");
  assert.deepEqual(seen, [2]);
  // Untouched parts of the tree are the same objects.
  const items = (st: typeof s) => (st.documents.get(1)?.root as { items: string[] }).items;
  assert.equal(items(s), items(state));
});

test("errors reject their request, and errors of no request go to the error listeners", async () => {
  const { client: c } = client();
  const hello = c.hello();
  send(c, { type: "reply", id: 1, reply: { kind: "welcome", protocol: PROTOCOL, snapshot } });
  await hello;
  const failed = c.undo();
  send(c, { type: "error", id: 2, error: { code: "unknown_document", message: "document 9 is not open", doc: 9 } });
  await assert.rejects(failed, (e: unknown) => e instanceof IpcRequestError && e.code === "unknown_document" && e.doc === 9);

  const errors: Error[] = [];
  c.onError((e) => errors.push(e));
  send(c, { type: "error", id: null, error: { code: "bad_message", message: "not a request" } });
  assert.equal(errors.length, 1);
  assert.equal((errors[0] as IpcRequestError).code, "bad_message");
});

test("a mirror that parts from the core asks for a new snapshot", async () => {
  const { client: c, sent } = client();
  const errors: Error[] = [];
  c.onError((e) => errors.push(e));
  const hello = c.hello();
  send(c, { type: "reply", id: 1, reply: { kind: "welcome", protocol: PROTOCOL, snapshot } });
  await hello;
  send(c, { type: "events", events: [{ event: "changed", doc: 7, ops: [] }] });
  assert.equal(errors[0]?.name, "MirrorError");
  const state = () => c.state; // (asserting on c.state itself would narrow it for good)
  assert.equal(state(), null);
  assert.deepEqual(sent.at(-1)?.request, { type: "snapshot" });
  send(c, { type: "reply", id: sent.at(-1)!.id, reply: { kind: "snapshot", snapshot } });
  assert.equal(state()?.documents.size, 1);
});

test("recovery and disk lists replace the mirror's; notices and file changes go to their listeners", async () => {
  const { client: c } = client();
  const hello = c.hello();
  send(c, { type: "reply", id: 1, reply: { kind: "welcome", protocol: PROTOCOL, snapshot } });
  await hello;
  const notices: [string, boolean][] = [];
  let listed = 0;
  c.onNotice((text, error) => notices.push([text, error]));
  c.onFilesChanged(() => listed++);
  send(c, { type: "recovery", recoverable: [{ file: "A.fthing", new: false, disk_changed: true }] });
  send(c, { type: "disk", changes: [{ doc: 1, change: "modified" }] });
  send(c, { type: "notice", text: "Reloaded A.fthing: it changed on disk", error: false });
  send(c, { type: "files_changed" });
  const state = () => c.state;
  assert.equal(state()?.recovery[0]?.disk_changed, true);
  assert.deepEqual(state()?.disk, [{ doc: 1, change: "modified" }]);
  assert.deepEqual(notices, [["Reloaded A.fthing: it changed on disk", false]]);
  assert.equal(listed, 1);
  send(c, { type: "disk", changes: [] });
  assert.deepEqual(state()?.disk, []);
});
