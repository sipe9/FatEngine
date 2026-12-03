// Replays a session the core recorded through the client and its mirror, and checks the
// mirror against the core's state at each checkpoint. Run by `cargo test -p fe_editor_ipc`:
//
//   node editor/ui/src/ipc/replay.ts <transcript.json>
//
// The transcript: `{"messages": [text, ...], "checkpoints": [{"after": i, "snapshot": ...}]}`,
// where a checkpoint holds the core's snapshot after message `i`. Objects compare without
// regard to key order (see mirror.ts on integer-like keys); everything else exactly.

import { readFileSync } from "node:fs";

import type { Snapshot } from "../../../schema/ipc";
import { Client } from "./client.ts";
import { toSnapshot } from "./mirror.ts";

interface Transcript {
  messages: string[];
  checkpoints: { after: number; snapshot: Snapshot }[];
}

/** The first difference between `a` and `b` (a path and both values), or null. */
function difference(a: unknown, b: unknown, at = ""): string | null {
  if (Array.isArray(a) && Array.isArray(b)) {
    if (a.length !== b.length) {
      return `${at}: ${a.length} elements, expected ${b.length}`;
    }
    for (let i = 0; i < a.length; i++) {
      const d = difference(a[i], b[i], `${at}/${i}`);
      if (d !== null) {
        return d;
      }
    }
    return null;
  }
  const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
  if (isObject(a) && isObject(b)) {
    const keys = new Set([...Object.keys(a), ...Object.keys(b)]);
    for (const k of [...keys].sort()) {
      if (!Object.hasOwn(a, k) || !Object.hasOwn(b, k)) {
        return `${at}/${k}: present in only one`;
      }
      const d = difference(a[k], b[k], `${at}/${k}`);
      if (d !== null) {
        return d;
      }
    }
    return null;
  }
  return Object.is(a, b) ? null : `${at}: ${JSON.stringify(a)}, expected ${JSON.stringify(b)}`;
}

const file = process.argv[2];
if (file === undefined) {
  console.error("usage: node replay.ts <transcript.json>");
  process.exit(2);
}
const transcript = JSON.parse(readFileSync(file, "utf8")) as Transcript;
const client = new Client(() => {});
const errors: string[] = [];
client.onError((e) => {
  // Errors of no request are part of a session (a bad message); a parted mirror is not.
  if (e.name === "MirrorError") {
    errors.push(e.message);
  }
});
let next = 0;
for (const [i, text] of transcript.messages.entries()) {
  client.receive(text);
  if (errors.length > 0) {
    console.error(`message ${i}: the mirror parted from the core: ${errors[0]}\n${text}`);
    process.exit(1);
  }
  while (next < transcript.checkpoints.length && transcript.checkpoints[next]!.after === i) {
    const expected = transcript.checkpoints[next]!.snapshot;
    const state = client.state;
    const d = state === null ? "no state" : difference(toSnapshot(state), expected);
    if (d !== null) {
      console.error(`checkpoint ${next} (after message ${i}): ${d}`);
      process.exit(1);
    }
    next++;
  }
}
if (next !== transcript.checkpoints.length) {
  console.error(`only ${next} of ${transcript.checkpoints.length} checkpoints were reached`);
  process.exit(1);
}
console.log(`replayed ${transcript.messages.length} messages, ${next} checkpoints`);
