// The Outliner's tree for a map document: the map, its environment, the scenes it places and
// its lights. Plain functions over the document's JSON, so Node tests them; Outliner.tsx draws
// them and Details shows the row chosen.

import type { Json } from "../inspector/controls.ts";

export type OutlineKind =
  | "map"
  | "folder"
  | "sun"
  | "sky"
  | "exposure"
  | "gi"
  | "instance-field"
  | "scene"
  | "point-light"
  | "spot-light"
  | "light-field";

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
  /** Unique within the tree. */
  key: string;
  label: string;
  kind: OutlineKind;
  /** The JSON pointer of a row the model selects (list entries): placements and lights.
   *  Selecting these is the document's selection, shared with the inspector and the
   *  viewports; the other rows only choose what Details shows. */
  path?: string;
  /** What Details shows for it; folders have none. */
  focus?: Focus;
  /** Dim text after the label. */
  note?: string;
  children?: OutlineNode[];
}

export const LIGHTING = "/settings/lighting";

/** What Details shows for a map's own row: the map's settings without its placements and
 *  lights, which have rows of their own. */
export const MAP_FOCUS: Focus = { kind: "all", summarized: ["/settings/scenes", `${LIGHTING}/lights`] };

function object(v: Json | undefined): { [key: string]: Json } | undefined {
  return v !== null && typeof v === "object" && !Array.isArray(v) ? v : undefined;
}

function list(v: Json | undefined): Json[] {
  return Array.isArray(v) ? v : [];
}

/** The tree of map document `root` (the top is "Map", its `name` or `fallbackName` beside it),
 *  naming placed scenes with `sceneName` (undefined: not known yet, or no such asset). */
export function outlineOf(root: Json, fallbackName: string, sceneName: (guid: string) => string | undefined): OutlineNode {
  const doc = object(root) ?? {};
  const settings = object(doc.settings) ?? {};
  const lighting = object(settings.lighting);
  const name = typeof doc.name === "string" && doc.name !== "" ? doc.name : fallbackName;

  const category = (key: string, label: string, kind: OutlineKind, note?: string): OutlineNode => ({
    key,
    label,
    kind,
    focus: { kind: "category", path: LIGHTING, category: label },
    ...(note === undefined ? {} : { note }),
  });
  const environment: OutlineNode[] = [
    category("sun", "Sun", "sun"),
    category("sky", "Sky", "sky"),
    category("exposure", "Exposure", "exposure"),
    category("gi", "Global illumination", "gi", lighting?.gi === undefined || lighting.gi === null ? "off" : undefined),
  ];
  if (object(settings.instance_field) !== undefined) {
    const path = "/settings/instance_field";
    environment.push({ key: path, label: "Instance field", kind: "instance-field", focus: { kind: "entry", path } });
  }

  const scenes = list(settings.scenes).map((placement, i): OutlineNode => {
    const path = `/settings/scenes/${i}`;
    const guid = object(placement)?.scene;
    const label = (typeof guid === "string" ? sceneName(guid) : undefined) ?? "Scene";
    return { key: path, label, kind: "scene", path, focus: { kind: "entry", path } };
  });

  let spots = 0;
  let points = 0;
  const lights = list(lighting?.lights).map((light, i): OutlineNode => {
    const path = `${LIGHTING}/lights/${i}`;
    const spot = object(object(light)?.spot) !== undefined;
    const label = spot ? `Spot light ${++spots}` : `Point light ${++points}`;
    return { key: path, label, kind: spot ? "spot-light" : "point-light", path, focus: { kind: "entry", path } };
  });
  if (object(lighting?.light_field) !== undefined) {
    const path = `${LIGHTING}/light_field`;
    lights.push({ key: path, label: "Light field", kind: "light-field", focus: { kind: "entry", path } });
  }

  const folder = (key: string, label: string, children: OutlineNode[]): OutlineNode[] =>
    children.length === 0 ? [] : [{ key, label, kind: "folder", note: String(children.length), children }];
  return {
    key: "map",
    label: "Map",
    kind: "map",
    note: name,
    focus: MAP_FOCUS,
    children: [
      { key: "environment", label: "Environment", kind: "folder", children: environment },
      ...folder("scenes", "Scenes", scenes),
      ...folder("lights", "Lights", lights),
    ],
  };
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
