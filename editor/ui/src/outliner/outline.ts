// The Outliner's tree for a map document: the map; a System folder with its environment; the
// map's own folders; the scenes it places and its lights, each in its folder or at the top.
// Plain functions over the document's JSON, so Node tests them; Outliner.tsx draws them and
// Details shows the row chosen. Names, folders, hidden and locked come from each entity's
// `editor` section and the map's `editor.folders` (the cooker ignores both).

import type { Json } from "../inspector/controls.ts";

export type OutlineKind =
  | "map"
  | "folder"
  | "system"
  | "sun"
  | "sky"
  | "exposure"
  | "gi"
  | "instance-field"
  | "scene"
  | "point-light"
  | "spot-light"
  | "light-field";

/** The Outliner's filter groups. */
export type Category = "scenes" | "lights" | "system";
export const CATEGORIES: readonly { id: Category; label: string }[] = [
  { id: "scenes", label: "Placed scenes" },
  { id: "lights", label: "Lights" },
  { id: "system", label: "System" },
];

/** What Details shows for a row. */
export type Focus =
  /** The whole document; the lists in `summarized` (pointers) as a count and an add button,
   *  their entries chosen in the Outliner or a viewport. */
  | { kind: "all"; summarized?: readonly string[] }
  /** One category of the struct at `path` (the lighting's Sun fields). */
  | { kind: "category"; path: string; category: string }
  /** The value at `path` (a placement, a light). */
  | { kind: "entry"; path: string };

export interface OutlineNode {
  /** Unique within the tree: entities by pointer, folders `folder:${path}`. */
  key: string;
  label: string;
  kind: OutlineKind;
  /** The JSON pointer of a row the model selects (placements and lights). Selecting these is
   *  the document's selection, shared with the inspector and the viewports; the other rows
   *  only choose what Details shows. */
  path?: string;
  /** What Details shows for it; folders have none. */
  focus?: Focus;
  /** Dim text after the label. */
  note?: string;
  children?: OutlineNode[];
  /** A folder of the map's own: its path ("Props/Chairs"). An entity: the folder holding it. */
  folder?: string;
  /** Placements and lights: their editor flags. Folders: whether everything inside is (true),
   *  nothing is (false), or some is ("mixed"). System rows have none. */
  hidden?: boolean | "mixed";
  locked?: boolean | "mixed";
}

export const LIGHTING = "/settings/lighting";
export const SCENES = "/settings/scenes";
export const LIGHTS = `${LIGHTING}/lights`;

/** What Details shows for a map's own row: the map's settings without its placements and
 *  lights, which have rows of their own. */
export const MAP_FOCUS: Focus = { kind: "all", summarized: [SCENES, LIGHTS] };

export interface OutlineOptions {
  /** Groups left out (unchecked in Filter). */
  hidden?: ReadonlySet<Category>;
  /** Rows whose label contains this (any case), with the folders that hold them. */
  search?: string;
}

/** An entity's editor section, read loosely. */
export interface EditorState {
  name?: string;
  folder?: string;
  hidden?: boolean;
  locked?: boolean;
}

function object(v: Json | undefined): { [key: string]: Json } | undefined {
  return v !== null && typeof v === "object" && !Array.isArray(v) ? v : undefined;
}

function list(v: Json | undefined): Json[] {
  return Array.isArray(v) ? v : [];
}

export function editorOf(entity: Json | undefined): EditorState {
  const e = object(object(entity)?.editor);
  if (e === undefined) return {};
  return {
    ...(typeof e.name === "string" && e.name !== "" ? { name: e.name } : {}),
    ...(typeof e.folder === "string" && e.folder !== "" ? { folder: e.folder } : {}),
    ...(e.hidden === true ? { hidden: true } : {}),
    ...(e.locked === true ? { locked: true } : {}),
  };
}

/** The map's folders: its list and every folder an entity sits in, with their parents. */
export function foldersOf(root: Json): string[] {
  const doc = object(root) ?? {};
  const settings = object(doc.settings) ?? {};
  const all = new Set<string>();
  const add = (path: string) => {
    const parts = path.split("/").filter((p) => p !== "");
    for (let i = 1; i <= parts.length; i++) all.add(parts.slice(0, i).join("/"));
  };
  for (const f of list(object(doc.editor)?.folders)) if (typeof f === "string") add(f);
  for (const e of [...list(settings.scenes), ...list(object(settings.lighting)?.lights)]) {
    const folder = editorOf(e).folder;
    if (folder !== undefined) add(folder);
  }
  return [...all].sort((a, b) => a.localeCompare(b));
}

/** The last part of a folder path. */
export function folderName(path: string): string {
  return path.slice(path.lastIndexOf("/") + 1);
}

/** The folder holding folder `path` ("" at the top). */
export function parentFolder(path: string): string {
  const slash = path.lastIndexOf("/");
  return slash < 0 ? "" : path.slice(0, slash);
}

/** Every entity of the map with what the Outliner shows of it, in document order. */
export function entitiesOf(root: Json, sceneName: (guid: string) => string | undefined): OutlineNode[] {
  const settings = object(object(root)?.settings) ?? {};
  const lighting = object(settings.lighting);
  const scenes = list(settings.scenes).map((placement, i): OutlineNode => {
    const path = `${SCENES}/${i}`;
    const guid = object(placement)?.scene;
    const e = editorOf(placement);
    const label = e.name ?? (typeof guid === "string" ? sceneName(guid) : undefined) ?? "Scene";
    return entity(path, label, "scene", e);
  });
  let spots = 0;
  let points = 0;
  const lights = list(lighting?.lights).map((light, i): OutlineNode => {
    const path = `${LIGHTS}/${i}`;
    const spot = object(object(light)?.spot) !== undefined;
    const e = editorOf(light);
    const label = e.name ?? (spot ? `Spot light ${++spots}` : `Point light ${++points}`);
    return entity(path, label, spot ? "spot-light" : "point-light", e);
  });
  return [...scenes, ...lights];
}

function entity(path: string, label: string, kind: OutlineKind, e: EditorState): OutlineNode {
  return {
    key: path,
    label,
    kind,
    path,
    focus: { kind: "entry", path },
    hidden: e.hidden === true,
    locked: e.locked === true,
    ...(e.folder === undefined ? {} : { folder: e.folder }),
  };
}

function categoryOf(node: OutlineNode): Category {
  return node.kind === "scene" ? "scenes" : "lights";
}

/** The tree of map document `root` (the top is "Map", its `name` or `fallbackName` beside it),
 *  naming placed scenes with `sceneName` (undefined: not known yet, or no such asset). */
export function outlineOf(
  root: Json,
  fallbackName: string,
  sceneName: (guid: string) => string | undefined,
  options: OutlineOptions = {},
): OutlineNode {
  const doc = object(root) ?? {};
  const settings = object(doc.settings) ?? {};
  const lighting = object(settings.lighting);
  const name = typeof doc.name === "string" && doc.name !== "" ? doc.name : fallbackName;
  const needle = (options.search ?? "").trim().toLowerCase();
  const matches = (label: string) => needle === "" || label.toLowerCase().includes(needle);
  const shows = (c: Category) => !(options.hidden?.has(c) ?? false);

  const category = (key: string, label: string, kind: OutlineKind, note?: string): OutlineNode => ({
    key,
    label,
    kind,
    focus: { kind: "category", path: LIGHTING, category: label },
    ...(note === undefined ? {} : { note }),
  });
  const system: OutlineNode[] = [
    category("sun", "Sun", "sun"),
    category("sky", "Sky", "sky"),
    category("exposure", "Exposure", "exposure"),
    category("gi", "Global illumination", "gi", lighting?.gi === undefined || lighting.gi === null ? "off" : undefined),
  ];
  if (object(settings.instance_field) !== undefined) {
    const path = "/settings/instance_field";
    system.push({ key: path, label: "Instance field", kind: "instance-field", focus: { kind: "entry", path } });
  }
  if (object(lighting?.light_field) !== undefined) {
    const path = `${LIGHTING}/light_field`;
    system.push({ key: path, label: "Light field", kind: "light-field", focus: { kind: "entry", path } });
  }

  // Entities by folder ("" the top), then folders nested by path.
  const byFolder = new Map<string, OutlineNode[]>();
  for (const e of entitiesOf(root, sceneName)) {
    if (!shows(categoryOf(e)) || !matches(e.label)) continue;
    const at = e.folder ?? "";
    byFolder.set(at, [...(byFolder.get(at) ?? []), e]);
  }
  const folders = foldersOf(root);
  const build = (parent: string): OutlineNode[] => {
    const subfolders = folders
      .filter((f) => parentFolder(f) === parent)
      .flatMap((f): OutlineNode[] => {
        const children = build(f);
        // Searching: a folder shows when its name matches or something inside does.
        if (needle !== "" && children.length === 0 && !matches(folderName(f))) return [];
        return [
          {
            key: `folder:${f}`,
            label: folderName(f),
            kind: "folder",
            folder: f,
            children,
            hidden: summary(children, (n) => n.hidden),
            locked: summary(children, (n) => n.locked),
          },
        ];
      });
    return [...subfolders, ...(byFolder.get(parent) ?? [])];
  };

  const systemShown = shows("system") ? system.filter((n) => matches(n.label)) : [];
  const systemFolder: OutlineNode[] =
    systemShown.length > 0 ? [{ key: "system", label: "System", kind: "system", children: systemShown }] : [];
  return {
    key: "map",
    label: "Map",
    kind: "map",
    note: name,
    focus: MAP_FOCUS,
    children: [...systemFolder, ...build("")],
  };
}

/** A folder's flag from its contents: true when every entity inside has it, false when none
 *  does, else "mixed"; an empty folder has it off. */
function summary(children: OutlineNode[], flag: (n: OutlineNode) => boolean | "mixed" | undefined): boolean | "mixed" {
  const values = children.map(flag).filter((v) => v !== undefined);
  if (values.length === 0) return false;
  if (values.every((v) => v === true)) return true;
  if (values.every((v) => v === false)) return false;
  return "mixed";
}

/** The entities a row stands for, by pointer: itself, or everything inside a folder. */
export function entitiesIn(node: OutlineNode): string[] {
  if (node.path !== undefined) return [node.path];
  return (node.children ?? []).flatMap(entitiesIn);
}

/** The rows shown, in order, with their depth: a node's children follow it unless its key is
 *  in `collapsed`. */
export function visibleRows(node: OutlineNode, collapsed: ReadonlySet<string>, depth = 0): { node: OutlineNode; depth: number }[] {
  const rows = [{ node, depth }];
  if (node.children !== undefined && !collapsed.has(node.key)) {
    for (const child of node.children) rows.push(...visibleRows(child, collapsed, depth + 1));
  }
  return rows;
}

/** A folder path not in `taken`, under `parent`: "New Folder", "New Folder 2", ... */
export function freshFolder(taken: readonly string[], parent: string, base = "New Folder"): string {
  const at = (n: string) => (parent === "" ? n : `${parent}/${n}`);
  for (let i = 1; ; i++) {
    const candidate = at(i === 1 ? base : `${base} ${i}`);
    if (!taken.includes(candidate)) return candidate;
  }
}
