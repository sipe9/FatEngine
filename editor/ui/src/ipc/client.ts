// The UI's end of the editor IPC (fe_editor_ipc): sends requests, matches replies to them,
// and keeps a mirror of the core's state from the events. It knows no transport: give it a
// function that sends text, and hand it every text the core sends.
//
// The core sends the events a request caused before its reply, so when a request's promise
// resolves, `state` already includes what it did.

import type {
  ErrorCode,
  FileEntry,
  GizmoOptions,
  JsonValue,
  ProtocolVersion,
  Reply,
  Request,
  ServerMessage,
  StackPreviews,
  ViewportStats,
} from "../../../schema/ipc";
import { MirrorError, receive, type State } from "./mirror.ts";

/** A `material_previews` answer: the thumbnails, or why there are none. */
export interface MaterialPreviewsAnswer {
  doc: number;
  key: number;
  previews: StackPreviews | null;
  error: string | null;
}

/** The protocol this client speaks (the type fails to compile when the core's changes). */
export const PROTOCOL: ProtocolVersion = 2;

/** A request the core refused (it changed nothing). */
export class IpcRequestError extends Error {
  name = "IpcRequestError";
  readonly code: ErrorCode;
  readonly doc: number | null;
  readonly path: string | null;

  constructor(code: ErrorCode, message: string, doc: number | null, path: string | null) {
    super(message);
    this.code = code;
    this.doc = doc;
    this.path = path;
  }
}

interface Pending {
  resolve: (reply: Reply) => void;
  reject: (error: Error) => void;
}

export class Client {
  readonly #send: (text: string) => void;
  #nextId = 1;
  readonly #pending = new Map<number, Pending>();
  #state: State | null = null;
  readonly #listeners = new Set<(state: State) => void>();
  readonly #errorListeners = new Set<(error: Error) => void>();
  readonly #noticeListeners = new Set<(text: string, error: boolean) => void>();
  readonly #filesListeners = new Set<() => void>();
  readonly #pickedListeners = new Set<(doc: number) => void>();
  readonly #statsListeners = new Set<(viewport: string, stats: ViewportStats) => void>();
  readonly #gizmoListeners = new Set<(viewport: string, gizmo: GizmoOptions) => void>();
  readonly #previewListeners = new Set<(answer: MaterialPreviewsAnswer) => void>();
  readonly #closeListeners = new Set<(files: string[]) => void>();

  constructor(send: (text: string) => void) {
    this.#send = send;
  }

  /** The mirrored state (`null` until `hello` is answered). */
  get state(): State | null {
    return this.#state;
  }

  /** Calls `listener` with each new state; returns the unsubscribe function. */
  subscribe(listener: (state: State) => void): () => void {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  /**
   * Calls `listener` with errors that belong to no request: a message the core could not
   * read, or a mirror that parted from the core (the client asks for a new snapshot).
   */
  onError(listener: (error: Error) => void): () => void {
    this.#errorListeners.add(listener);
    return () => this.#errorListeners.delete(listener);
  }

  /** Calls `listener` with each notice the core sends outside requests (a document reloaded
   *  because its file changed, autosave failing). */
  onNotice(listener: (text: string, error: boolean) => void): () => void {
    this.#noticeListeners.add(listener);
    return () => this.#noticeListeners.delete(listener);
  }

  /** Calls `listener` when files were added, removed or renamed under the content folder. */
  onFilesChanged(listener: () => void): () => void {
    this.#filesListeners.add(listener);
    return () => this.#filesListeners.delete(listener);
  }

  /** Calls `listener` with the document a viewport click changed the selection of. */
  onPicked(listener: (doc: number) => void): () => void {
    this.#pickedListeners.add(listener);
    return () => this.#pickedListeners.delete(listener);
  }

  /** Calls `listener` with a viewport's stats (sent for viewports that ask for them). */
  onViewportStats(listener: (viewport: string, stats: ViewportStats) => void): () => void {
    this.#statsListeners.add(listener);
    return () => this.#statsListeners.delete(listener);
  }

  /** Calls `listener` with each `material_previews` answer (thumbnails or why there are
   *  none), for whichever document asked. */
  onMaterialPreviews(listener: (answer: MaterialPreviewsAnswer) => void): () => void {
    this.#previewListeners.add(listener);
    return () => this.#previewListeners.delete(listener);
  }

  /** Asks for thumbnails of material document `doc`'s stack, `size` texels a side; they come
   *  later to `onMaterialPreviews` with `key`. */
  async materialPreviews(doc: number, key: number, size: number): Promise<void> {
    expect(await this.request({ type: "material_previews", doc, key, size }), "done");
  }

  /** Calls `listener` when a viewport's keys changed its gizmo (Q W E R, X). */
  onViewportGizmo(listener: (viewport: string, gizmo: GizmoOptions) => void): () => void {
    this.#gizmoListeners.add(listener);
    return () => this.#gizmoListeners.delete(listener);
  }

  /** Calls `listener` with the unsaved files when the window is closing: the UI asks, then
   *  calls `quit` (or nothing, to stay open). */
  onConfirmClose(listener: (files: string[]) => void): () => void {
    this.#closeListeners.add(listener);
    return () => this.#closeListeners.delete(listener);
  }

  /** Takes in a text the core sent. */
  receive(text: string): void {
    const message = JSON.parse(text) as ServerMessage;
    this.#mirror(message);
    if (message.type === "notice") {
      for (const listener of this.#noticeListeners) listener(message.text, message.error);
    } else if (message.type === "files_changed") {
      for (const listener of this.#filesListeners) listener();
    } else if (message.type === "picked") {
      for (const listener of this.#pickedListeners) listener(message.doc);
    } else if (message.type === "viewport_stats") {
      for (const listener of this.#statsListeners) listener(message.viewport, message.stats);
    } else if (message.type === "material_previews") {
      const answer = { doc: message.doc, key: message.key, previews: message.previews ?? null, error: message.error ?? null };
      for (const listener of this.#previewListeners) listener(answer);
    } else if (message.type === "viewport_gizmo") {
      for (const listener of this.#gizmoListeners) listener(message.viewport, message.gizmo);
    } else if (message.type === "confirm_close") {
      for (const listener of this.#closeListeners) listener(message.files);
    } else if (message.type === "reply") {
      this.#settle(message.id)?.resolve(message.reply);
    } else if (message.type === "error") {
      const e = message.error;
      const error = new IpcRequestError(e.code, e.message, e.doc ?? null, e.path ?? null);
      const pending = message.id === null || message.id === undefined ? undefined : this.#settle(message.id);
      if (pending === undefined) {
        this.#report(error);
      } else {
        pending.reject(error);
      }
    }
  }

  /** Sends a request; resolves with its reply, rejects with an `IpcRequestError`. */
  request(request: Request): Promise<Reply> {
    const id = this.#nextId++;
    return new Promise((resolve, reject) => {
      this.#pending.set(id, { resolve, reject });
      this.#send(JSON.stringify({ id, request }));
    });
  }

  /** The first request: checks the protocol and fills the mirror. */
  async hello(): Promise<State> {
    await this.request({ type: "hello", protocol: PROTOCOL });
    return this.#state as State;
  }

  /** Runs a command; resolves with its result. */
  async execute(command: string, args: JsonValue = {}, mergeKey?: string): Promise<JsonValue> {
    const request: Request = mergeKey === undefined
      ? { type: "execute", command, arguments: args }
      : { type: "execute", command, arguments: args, merge_key: mergeKey };
    return expect(await this.request(request), "value").value;
  }

  async seal(): Promise<void> {
    expect(await this.request({ type: "seal" }), "done");
  }

  /** Resolves with the label undone (`null`: nothing to undo). */
  async undo(): Promise<string | null> {
    return expect(await this.request({ type: "undo" }), "label").label ?? null;
  }

  async redo(): Promise<string | null> {
    return expect(await this.request({ type: "redo" }), "label").label ?? null;
  }

  /** Opens a file (or finds it open); resolves with its document id. */
  async open(file: string): Promise<number> {
    return expect(await this.request({ type: "open", file }), "doc").doc;
  }

  /** Closes the window as its close button does (asking about unsaved changes first). */
  async closeWindow(): Promise<void> {
    expect(await this.request({ type: "close_window" }), "done");
  }

  /** Makes the window fill its monitor without a frame, or puts it back (F11). */
  async setFullscreen(on: boolean): Promise<void> {
    expect(await this.request({ type: "set_fullscreen", on }), "done");
  }

  /** Closes the editor, saving every dirty document first when `save`. */
  async quit(save: boolean): Promise<void> {
    expect(await this.request({ type: "quit", save }), "done");
  }

  async close(doc: number): Promise<void> {
    expect(await this.request({ type: "close", doc }), "done");
  }

  async save(doc: number): Promise<void> {
    expect(await this.request({ type: "save", doc }), "done");
  }

  /** Resolves with the documents saved. */
  async saveAll(): Promise<number[]> {
    return expect(await this.request({ type: "save_all" }), "docs").docs;
  }

  async reload(doc: number): Promise<void> {
    expect(await this.request({ type: "reload", doc }), "done");
  }

  /** Recovers these files' autosaved changes; resolves with their documents. */
  async recover(files: string[]): Promise<number[]> {
    return expect(await this.request({ type: "recover", files }), "docs").docs;
  }

  /** Throws away what is left to recover. */
  async discardRecovery(): Promise<void> {
    expect(await this.request({ type: "discard_recovery" }), "done");
  }

  /** Keeps the editor's version of a document whose file changed on disk. */
  async keepChanges(doc: number): Promise<void> {
    expect(await this.request({ type: "keep_changes", doc }), "done");
  }

  /** The files `open` can open, under the project's content folder, and every folder there;
   *  and the engine's content files (`Engine/...`), which pickers offer too. */
  async files(): Promise<{ root: string | null; files: FileEntry[]; folders: string[]; engine: FileEntry[] }> {
    const reply = expect(await this.request({ type: "files" }), "files");
    return { root: reply.root ?? null, files: reply.files, folders: reply.folders ?? [], engine: reply.engine ?? [] };
  }

  // The content browser's file operations. Names are relative to the content folder, with
  // `/` separators.

  async createFolder(name: string): Promise<void> {
    expect(await this.request({ type: "create_folder", name }), "done");
  }

  /** Writes a new asset from a starter document; resolves with its name. */
  async newAsset(name: string, root: JsonValue): Promise<string> {
    return only(expect(await this.request({ type: "new_asset", name, root }), "names").names);
  }

  /** Renames a file or folder to the whole name `to`; resolves with it. */
  async rename(name: string, to: string): Promise<string> {
    return only(expect(await this.request({ type: "rename", name, to }), "names").names);
  }

  /** Moves files and folders into `folder`; resolves with their new names. */
  async move(names: string[], folder: string): Promise<string[]> {
    return expect(await this.request({ type: "move", names, folder }), "names").names;
  }

  /** Copies a file with a fresh GUID; resolves with the copy's name. */
  async duplicate(name: string): Promise<string> {
    return only(expect(await this.request({ type: "duplicate", name }), "names").names);
  }

  /** The files that reference these files (or what these folders hold). */
  async references(names: string[]): Promise<string[]> {
    return expect(await this.request({ type: "references", names }), "names").names;
  }

  /** Deletes files and folders (to the recycle bin). */
  async deleteFiles(names: string[]): Promise<void> {
    expect(await this.request({ type: "delete", names }), "done");
  }

  #mirror(message: ServerMessage): void {
    let next: State | null;
    try {
      next = receive(this.#state, message);
    } catch (e) {
      if (!(e instanceof MirrorError)) {
        throw e;
      }
      // Parted from the core: start over from a fresh snapshot.
      this.#state = null;
      this.#report(e);
      this.request({ type: "snapshot" }).catch((error: Error) => this.#report(error));
      return;
    }
    if (next !== this.#state && next !== null) {
      this.#state = next;
      for (const listener of this.#listeners) {
        listener(next);
      }
    }
  }

  #settle(id: number): Pending | undefined {
    const pending = this.#pending.get(id);
    this.#pending.delete(id);
    return pending;
  }

  #report(error: Error): void {
    for (const listener of this.#errorListeners) {
      listener(error);
    }
  }
}

/** The reply, which must be of `kind`. */
function expect<K extends Reply["kind"]>(reply: Reply, kind: K): Extract<Reply, { kind: K }> {
  if (reply.kind !== kind) {
    throw new IpcRequestError("bad_message", `expected a '${kind}' reply, got '${reply.kind}'`, null, null);
  }
  return reply as Extract<Reply, { kind: K }>;
}

function only(names: string[]): string {
  const name = names[0];
  if (name === undefined) throw new Error("the core named nothing");
  return name;
}
