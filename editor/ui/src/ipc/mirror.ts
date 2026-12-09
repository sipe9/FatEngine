// The UI's copy of the editor core's state, rebuilt from the snapshot `hello` returns and
// the events after it (fe_editor_ipc). The Rust `Mirror` is the reference this one is tested
// against (`cargo test -p fe_editor_ipc`).
//
// States are immutable: applying an event returns a new state that shares every document
// and subtree the event did not touch, so a UI can compare by identity to see what changed.
//
// One difference from the core: JavaScript objects list integer-like keys ("0", "10") first,
// so a document's field order can differ there. Values are the same.

import type {
  CommandInfo,
  DiskConflict,
  DocumentState,
  Event,
  Item,
  JsonValue,
  Op,
  RecoveryEntry,
  RendererState,
  ServerMessage,
  Snapshot,
} from "../../../schema/ipc";

export interface State {
  /** The open documents, by id. */
  readonly documents: ReadonlyMap<number, DocumentState>;
  /** The selection; the last item is the primary one. */
  readonly selection: readonly Item[];
  /** The label undo would undo. */
  readonly undo: string | null;
  /** The label redo would redo. */
  readonly redo: string | null;
  /** The commands `execute` runs, by name. */
  readonly commands: readonly CommandInfo[];
  /** Autosaved changes a session that did not close cleanly left to recover. */
  readonly recovery: readonly RecoveryEntry[];
  /** Open documents whose files changed on disk, waiting for a decision. */
  readonly disk: readonly DiskConflict[];
  /** The viewports' renderer. */
  readonly renderer: RendererState;
}

/** An event that does not fit the state: the mirror and the core have parted. */
export class MirrorError extends Error {
  name = "MirrorError";
}

type JsonObject = { [key: string]: JsonValue };

export function fromSnapshot(snapshot: Snapshot): State {
  return {
    documents: new Map(snapshot.documents.map((d) => [d.doc, d])),
    selection: snapshot.selection,
    undo: snapshot.undo ?? null,
    redo: snapshot.redo ?? null,
    commands: snapshot.commands,
    recovery: snapshot.recovery,
    disk: snapshot.disk,
    renderer: snapshot.renderer,
  };
}

/** The state as a snapshot (documents by id). */
export function toSnapshot(state: State): Snapshot {
  const documents = [...state.documents.values()].sort((a, b) => a.doc - b.doc);
  return {
    documents,
    selection: [...state.selection],
    undo: state.undo,
    redo: state.redo,
    commands: [...state.commands],
    recovery: [...state.recovery],
    disk: [...state.disk],
    renderer: state.renderer,
  };
}

/**
 * Takes in a message: events change the state, a snapshot replaces it, `recovery` and `disk`
 * replace their lists, `renderer` its state, other replies, errors and notices leave it as it
 * is.
 */
export function receive(state: State | null, message: ServerMessage): State | null {
  switch (message.type) {
    case "events":
      if (state === null) {
        throw new MirrorError("events before a snapshot");
      }
      return message.events.reduce(applyEvent, state);
    case "reply":
      if (message.reply.kind === "welcome" || message.reply.kind === "snapshot") {
        return fromSnapshot(message.reply.snapshot);
      }
      return state;
    case "recovery":
      return state === null ? null : { ...state, recovery: message.recoverable };
    case "disk":
      return state === null ? null : { ...state, disk: message.changes };
    case "renderer":
      return state === null ? null : { ...state, renderer: message.renderer };
    case "error":
    case "notice":
    case "files_changed":
    case "picked":
    case "viewport_stats":
    case "material_previews":
    case "viewport_gizmo":
    case "confirm_close":
      return state;
  }
}

export function applyEvent(state: State, event: Event): State {
  switch (event.event) {
    case "opened": {
      if (state.documents.has(event.doc)) {
        throw new MirrorError(`document ${event.doc} opened twice`);
      }
      const doc: DocumentState = { doc: event.doc, file: event.file, dirty: false, root: event.root };
      return { ...state, documents: new Map(state.documents).set(event.doc, doc) };
    }
    case "closed": {
      document(state, event.doc);
      const documents = new Map(state.documents);
      documents.delete(event.doc);
      return { ...state, documents };
    }
    case "moved":
      return withDocument(state, { ...document(state, event.doc), file: event.file });
    case "changed": {
      const doc = document(state, event.doc);
      const root = event.ops.reduce(applyOp, doc.root);
      return withDocument(state, { ...doc, root });
    }
    case "saved":
      document(state, event.doc);
      return state;
    case "dirty_changed":
      return withDocument(state, { ...document(state, event.doc), dirty: event.dirty });
    case "history_changed":
      return { ...state, undo: event.undo ?? null, redo: event.redo ?? null };
    case "selection_changed":
      return { ...state, selection: event.selection };
  }
}

function document(state: State, doc: number): DocumentState {
  const d = state.documents.get(doc);
  if (d === undefined) {
    throw new MirrorError(`document ${doc} is not open in the mirror`);
  }
  return d;
}

function withDocument(state: State, doc: DocumentState): State {
  return { ...state, documents: new Map(state.documents).set(doc.doc, doc) };
}

/** The tokens of a JSON Pointer (RFC 6901): `""` is the root, `/a~1b/c~0d` is `["a/b", "c~d"]`. */
export function parsePointer(pointer: string): string[] {
  if (pointer === "") {
    return [];
  }
  if (!pointer.startsWith("/")) {
    throw new MirrorError(`'${pointer}' is not a JSON Pointer`);
  }
  return pointer
    .slice(1)
    .split("/")
    .map((t) => t.replaceAll("~1", "/").replaceAll("~0", "~"));
}

/** An array index token: digits without a leading zero. */
function indexToken(token: string): number | null {
  return /^(0|[1-9][0-9]*)$/.test(token) ? Number(token) : null;
}

function isObject(value: JsonValue): value is JsonObject {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function hasField(object: JsonObject, key: string): boolean {
  return Object.prototype.hasOwnProperty.call(object, key);
}

/** The child at `token`, or undefined. */
function child(node: JsonValue, token: string): JsonValue | undefined {
  if (Array.isArray(node)) {
    const i = indexToken(token);
    return i !== null && i < node.length ? node[i] : undefined;
  }
  if (isObject(node)) {
    return hasField(node, token) ? node[token] : undefined;
  }
  return undefined;
}

/** `node` with its child at `token` replaced by `value` (the child must exist). */
function withChild(node: JsonValue, token: string, value: JsonValue): JsonValue {
  if (Array.isArray(node)) {
    const copy = [...node];
    copy[indexToken(token) as number] = value;
    return copy;
  }
  return Object.fromEntries(Object.entries(node as JsonObject).map(([k, v]) => [k, k === token ? value : v]));
}

/** `root` with the node at `tokens` replaced by `update(node)`. */
function updateAt(root: JsonValue, tokens: readonly string[], pointer: string, update: (node: JsonValue) => JsonValue): JsonValue {
  if (tokens.length === 0) {
    return update(root);
  }
  const [first, ...rest] = tokens as [string, ...string[]];
  const next = child(root, first);
  if (next === undefined) {
    throw new MirrorError(`nothing at '${pointer}'`);
  }
  return withChild(root, first, updateAt(next, rest, pointer, update));
}

/** Applies an op (as the core's `Op::apply` does) and returns the new tree. */
export function applyOp(root: JsonValue, op: Op): JsonValue {
  const tokens = parsePointer(op.path);
  switch (op.op) {
    case "replace":
      return updateAt(root, tokens, op.path, () => op.value);
    case "insert": {
      const last = tokens.pop();
      if (last === undefined) {
        throw new MirrorError("the root cannot be inserted");
      }
      return updateAt(root, tokens, op.path, (parent) => insert(parent, last, op.value, op.at ?? null, op.path));
    }
    case "remove": {
      const last = tokens.pop();
      if (last === undefined) {
        throw new MirrorError("the root cannot be removed");
      }
      return updateAt(root, tokens, op.path, (parent) => remove(parent, last, op.path));
    }
  }
}

function insert(parent: JsonValue, token: string, value: JsonValue, at: number | null, pointer: string): JsonValue {
  if (Array.isArray(parent)) {
    const index = token === "-" ? parent.length : indexToken(token);
    if (at !== null || index === null || index > parent.length) {
      throw new MirrorError(`cannot insert at '${pointer}'`);
    }
    return [...parent.slice(0, index), value, ...parent.slice(index)];
  }
  if (isObject(parent)) {
    const entries = Object.entries(parent);
    const index = at ?? entries.length;
    if (hasField(parent, token) || index > entries.length) {
      throw new MirrorError(`cannot insert at '${pointer}'`);
    }
    entries.splice(index, 0, [token, value]);
    return Object.fromEntries(entries);
  }
  throw new MirrorError(`cannot insert into a ${typeof parent} at '${pointer}'`);
}

function remove(parent: JsonValue, token: string, pointer: string): JsonValue {
  if (Array.isArray(parent)) {
    const index = indexToken(token);
    if (index === null || index >= parent.length) {
      throw new MirrorError(`nothing to remove at '${pointer}'`);
    }
    return [...parent.slice(0, index), ...parent.slice(index + 1)];
  }
  if (isObject(parent) && hasField(parent, token)) {
    return Object.fromEntries(Object.entries(parent).filter(([k]) => k !== token));
  }
  throw new MirrorError(`nothing to remove at '${pointer}'`);
}
