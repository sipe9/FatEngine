// What the Outliner changes in a map, as `doc.apply` ops (one undo step each): entities' editor
// sections (name, folder, hidden, locked), the map's folder list, and adding, duplicating,
// pasting and deleting placements and lights. Plain functions over the document's JSON, so Node tests them.

import type { Json } from "../inspector/controls.ts";
import { editorOf, type EditorState, foldersOf, LIGHTING, LIGHTS, parentFolder, SCENES } from "./outline.ts";

export type Op =
  | { op: "replace"; path: string; value: Json }
  | { op: "insert"; path: string; value: Json }
  | { op: "remove"; path: string };

type JsonObject = { [key: string]: Json };

function object(v: Json | undefined): JsonObject | undefined {
  return v !== null && typeof v === "object" && !Array.isArray(v) ? v : undefined;
}

function at(root: Json, pointer: string): Json | undefined {
  let node: Json | undefined = root;
  for (const token of pointer.split("/").slice(1)) {
    const key = token.replaceAll("~1", "/").replaceAll("~0", "~");
    if (Array.isArray(node)) node = node[Number(key)];
    else node = object(node)?.[key];
    if (node === undefined) return undefined;
  }
  return node;
}

/** The editor section as stored: fields in the canonical order, empty ones left out. */
function section(e: EditorState): JsonObject | undefined {
  const out: JsonObject = {};
  if (e.name !== undefined && e.name !== "") out.name = e.name;
  if (e.folder !== undefined && e.folder !== "") out.folder = e.folder;
  if (e.hidden === true) out.hidden = true;
  if (e.locked === true) out.locked = true;
  return Object.keys(out).length === 0 ? undefined : out;
}

/** Ops giving entity `path` editor state `next` (its section replaced, added or removed). */
function setEditor(root: Json, path: string, next: EditorState): Op[] {
  const had = object(at(root, path))?.editor !== undefined;
  const value = section(next);
  if (value === undefined) return had ? [{ op: "remove", path: `${path}/editor` }] : [];
  return [{ op: had ? "replace" : "insert", path: `${path}/editor`, value }];
}

function update(root: Json, paths: readonly string[], change: (e: EditorState) => EditorState): Op[] {
  return paths.flatMap((p) => (at(root, p) === undefined ? [] : setEditor(root, p, change(editorOf(at(root, p))))));
}

/** Hides or shows entities. */
export function setHidden(root: Json, paths: readonly string[], hidden: boolean): Op[] {
  return update(root, paths, (e) => ({ ...e, hidden }));
}

/** Locks or unlocks entities. */
export function setLocked(root: Json, paths: readonly string[], locked: boolean): Op[] {
  return update(root, paths, (e) => ({ ...e, locked }));
}

/** Names an entity ("" goes back to its default name). */
export function rename(root: Json, path: string, name: string): Op[] {
  return update(root, [path], (e) => ({ ...e, name: name.trim() }));
}

/** Moves entities into folder `folder` ("" the top). */
export function moveToFolder(root: Json, paths: readonly string[], folder: string): Op[] {
  return update(root, paths, (e) => ({ ...e, folder }));
}

/** Ops setting the map's folder list. */
function setFolders(root: Json, folders: string[]): Op[] {
  const editor = object(object(root)?.editor);
  const kept = [...new Set(folders)].sort((a, b) => a.localeCompare(b));
  if (editor === undefined) return kept.length === 0 ? [] : [{ op: "insert", path: "/editor", value: { folders: kept } }];
  const rest = Object.fromEntries(Object.entries(editor).filter(([k]) => k !== "folders"));
  const value: JsonObject = kept.length === 0 ? rest : { ...rest, folders: kept };
  return Object.keys(value).length === 0 ? [{ op: "remove", path: "/editor" }] : [{ op: "replace", path: "/editor", value }];
}

/** Adds folder `path` (and its parents) to the map's list. */
export function addFolder(root: Json, path: string): Op[] {
  return setFolders(root, [...foldersOf(root), path]);
}

function under(folder: string, path: string): boolean {
  return path === folder || path.startsWith(`${folder}/`);
}

function moved(folder: string, from: string, to: string): string {
  return to + folder.slice(from.length);
}

/** Every entity pointer of the map, in document order. */
function entityPaths(root: Json): string[] {
  const settings = object(object(root)?.settings);
  const scenes = Array.isArray(settings?.scenes) ? settings.scenes : [];
  const lights = object(settings?.lighting)?.lights;
  return [...scenes.map((_, i) => `${SCENES}/${i}`), ...(Array.isArray(lights) ? lights.map((_, i) => `${LIGHTS}/${i}`) : [])];
}

/** Renames (or moves) folder `from` to `to`, with its subfolders and what is inside. */
export function renameFolder(root: Json, from: string, to: string): Op[] {
  if (from === to || to === "" || under(from, to)) return [];
  const folders = foldersOf(root).map((f) => (under(from, f) ? moved(f, from, to) : f));
  const entities = entityPaths(root).filter((p) => {
    const f = editorOf(at(root, p)).folder;
    return f !== undefined && under(from, f);
  });
  return [
    ...setFolders(root, folders),
    ...entities.flatMap((p) => {
      const e = editorOf(at(root, p));
      return setEditor(root, p, { ...e, folder: moved(e.folder ?? "", from, to) });
    }),
  ];
}

/** Deletes folder `path` and its subfolders; what was inside moves to its parent. */
export function deleteFolder(root: Json, path: string): Op[] {
  const parent = parentFolder(path);
  const entities = entityPaths(root).filter((p) => {
    const f = editorOf(at(root, p)).folder;
    return f !== undefined && under(path, f);
  });
  return [
    ...setFolders(
      root,
      foldersOf(root).filter((f) => !under(path, f)),
    ),
    ...entities.flatMap((p) => setEditor(root, p, { ...editorOf(at(root, p)), folder: parent })),
  ];
}

/** Removes entities (later entries of a list first, so the earlier pointers hold). */
export function deleteEntities(paths: readonly string[]): Op[] {
  const index = (p: string) => Number(p.slice(p.lastIndexOf("/") + 1));
  const list = (p: string) => p.slice(0, p.lastIndexOf("/"));
  return [...new Set(paths)]
    .filter((p) => list(p) === SCENES || list(p) === LIGHTS)
    .sort((a, b) => (list(a) === list(b) ? index(b) - index(a) : list(a).localeCompare(list(b))))
    .map((path) => ({ op: "remove", path }));
}

function length(root: Json, pointer: string): number {
  const v = at(root, pointer);
  return Array.isArray(v) ? v.length : 0;
}

/** Copies of entities appended to their lists; returns the ops and the copies' pointers. */
export function duplicateEntities(root: Json, paths: readonly string[]): { ops: Op[]; added: string[] } {
  const next = { [SCENES]: length(root, SCENES), [LIGHTS]: length(root, LIGHTS) };
  const ops: Op[] = [];
  const added: string[] = [];
  for (const p of paths) {
    const value = at(root, p);
    const list = p.slice(0, p.lastIndexOf("/"));
    if (value === undefined || (list !== SCENES && list !== LIGHTS)) continue;
    const i = next[list] ?? 0;
    next[list] = i + 1;
    ops.push({ op: "insert", path: `${list}/${i}`, value: structuredClone(value) });
    added.push(`${list}/${i}`);
  }
  return { ops, added };
}

/** Placements and lights as copied (Ctrl+C, Ctrl+X): their JSON, in the selection's order. */
export interface Copied {
  scenes: Json[];
  lights: Json[];
}

/** Copies of the entities at `paths`; `null` when there are none. */
export function copyEntities(root: Json, paths: readonly string[]): Copied | null {
  const copied: Copied = { scenes: [], lights: [] };
  for (const p of paths) {
    const value = at(root, p);
    const list = p.slice(0, p.lastIndexOf("/"));
    if (value === undefined) continue;
    if (list === SCENES) copied.scenes.push(structuredClone(value));
    else if (list === LIGHTS) copied.lights.push(structuredClone(value));
  }
  return copied.scenes.length + copied.lights.length === 0 ? null : copied;
}

/** Ops appending `copied` to `root`'s lists where they were (creating the lists, and the
 *  lighting, when the map has none); a folder the map does not have is left out. Returns
 *  the ops and the new entries' pointers. */
export function pasteEntities(root: Json, copied: Copied): { ops: Op[]; added: string[] } {
  const folders = new Set(foldersOf(root));
  const fit = (value: Json): Json => {
    const o = object(value);
    if (o === undefined) return structuredClone(value);
    const e = editorOf(value);
    const { editor: _, ...rest } = structuredClone(o);
    const kept = section(e.folder !== undefined && !folders.has(e.folder) ? { ...e, folder: undefined } : e);
    return kept === undefined ? rest : { ...rest, editor: kept };
  };
  const ops: Op[] = [];
  const added: string[] = [];
  const place = (list: string, values: Json[], container: () => Op) => {
    if (values.length === 0) return;
    const n = length(root, list);
    if (at(root, list) === undefined) ops.push(container());
    else values.forEach((v, k) => ops.push({ op: "insert", path: `${list}/${n + k}`, value: v }));
    values.forEach((_, k) => added.push(`${list}/${n + k}`));
  };
  const scenes = copied.scenes.map(fit);
  const lights = copied.lights.map(fit);
  place(SCENES, scenes, () => ({ op: "insert", path: SCENES, value: scenes }));
  place(LIGHTS, lights, () =>
    at(root, LIGHTING) === undefined ? { op: "insert", path: LIGHTING, value: { lights } } : { op: "insert", path: LIGHTS, value: lights },
  );
  return { ops, added };
}

/** Ops appending `value` to the list at `list` (creating the list, and the lighting for a
 *  light, when the map has none); returns them and the new entry's pointer. */
function append(root: Json, list: string, value: Json): { ops: Op[]; added: string } {
  const n = length(root, list);
  if (at(root, list) !== undefined) return { ops: [{ op: "insert", path: `${list}/${n}`, value }], added: `${list}/${n}` };
  if (list === LIGHTS && at(root, LIGHTING) === undefined) {
    return { ops: [{ op: "insert", path: LIGHTING, value: { lights: [value] } }], added: `${LIGHTS}/0` };
  }
  return { ops: [{ op: "insert", path: list, value: [value] }], added: `${list}/0` };
}

function withFolder(value: JsonObject, folder: string): JsonObject {
  return folder === "" ? value : { ...value, editor: { folder } };
}

/** A placement of scene `guid` at the origin, in `folder`. */
export function addPlacement(root: Json, guid: string, folder = ""): { ops: Op[]; added: string } {
  return append(root, SCENES, withFolder({ scene: guid, translation: [0, 0, 0], rotation: [0, 0, 0], scale: 1 }, folder));
}

/** A point or spot light two metres up (a spot pointing down), in `folder`. */
export function addLight(root: Json, spot: boolean, folder = ""): { ops: Op[]; added: string } {
  const light: JsonObject = { position: [0, 2, 0], lumens: 800, color: [1, 1, 1], range: 0 };
  if (spot) light.spot = { direction: [0, -1, 0], inner_degrees: 20, outer_degrees: 30 };
  return append(root, LIGHTS, withFolder(light, folder));
}
