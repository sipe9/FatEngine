// The viewport's view modes (the renderer's debug views, by their `--vgeo-debug` names), its
// transform gizmo's choices and its on-screen stats as lines of text. Plain functions, so Node
// tests them.

import type { ActionCenter, GizmoOptions, GizmoSnap, GizmoSpace, GizmoTool, ViewportShow, ViewportStats } from "../../../schema/ipc";

export interface ViewMode {
  /** The renderer's name for it ("" for the lit picture). */
  id: string;
  label: string;
}

/** The view modes, in groups as the menu shows them. */
export const VIEW_MODES: readonly { heading: string; modes: readonly ViewMode[] }[] = [
  {
    heading: "Render",
    modes: [
      { id: "", label: "Lit" },
      { id: "reference", label: "Path trace" },
    ],
  },
  {
    heading: "Geometry",
    modes: [
      { id: "triangles", label: "Triangles" },
      { id: "clusters", label: "Clusters" },
      { id: "levels", label: "LOD levels" },
      { id: "raster", label: "Rasterizer" },
    ],
  },
  {
    heading: "Lighting",
    modes: [
      { id: "light-count", label: "Light count" },
      { id: "shadow-levels", label: "Shadow levels" },
      { id: "gi", label: "GI probes" },
      { id: "screen-probes", label: "GI screen probes" },
    ],
  },
  {
    heading: "Textures",
    modes: [
      { id: "vt-mip", label: "Virtual texture mips" },
      { id: "vt-residency", label: "Virtual texture residency" },
    ],
  },
  {
    heading: "Ray tracing",
    modes: [
      { id: "rt", label: "Instances" },
      { id: "rt-shading", label: "Hit shading" },
    ],
  },
];

/** The mode named `id`, or the lit picture for a name not in the list. */
export function viewMode(id: string): ViewMode {
  for (const group of VIEW_MODES) {
    const mode = group.modes.find((m) => m.id === id);
    if (mode !== undefined) return mode;
  }
  return { id: "", label: "Lit" };
}

const count = (n: number) => n.toLocaleString("en-US");
const plural = (n: number, one: string, many: string) => `${count(n)} ${n === 1 ? one : many}`;

/** The stats as lines: what they are about (the selection's name, or the map's), then counts,
 *  the size, the GPU's time and the frame rate. `selected`: the selected placements' names. */
export function statsLines(stats: ViewportStats, selected: readonly string[], mapName: string, realtime: boolean): { title: string; lines: string[] } {
  const picked = selected.length > 0;
  const title = !picked ? mapName : selected.length === 1 ? (selected[0] ?? "") : `${selected.length} selected`;
  const lines = picked
    ? [plural(stats.selected_triangles, "tri", "tris"), plural(stats.selected_instances, "instance", "instances")]
    : [plural(stats.triangles, "tri", "tris"), plural(stats.instances, "instance", "instances"), plural(stats.meshes, "mesh", "meshes"), plural(stats.lights, "light", "lights")];
  lines.push(`${stats.width} × ${stats.height}`);
  if (stats.gpu_ms !== null && stats.gpu_ms !== undefined) lines.push(`${stats.gpu_ms.toFixed(1)} ms GPU`);
  // Viewports render on demand: no frames in the last second means nothing changed.
  lines.push(stats.fps === 0 && !realtime ? "idle" : `${count(stats.fps)} fps`);
  return { title, lines };
}

/** The gizmo's tools, with their keys (the core takes the keys in the viewport). */
export const GIZMO_TOOLS: readonly { id: GizmoTool; label: string; key: string }[] = [
  { id: "select", label: "Select", key: "Q" },
  { id: "move", label: "Move", key: "W" },
  { id: "rotate", label: "Rotate", key: "E" },
  { id: "scale", label: "Scale (uniform)", key: "R" },
];

/** The gizmo's axes (X toggles World and Local). */
export const GIZMO_SPACES: readonly { id: GizmoSpace; label: string }[] = [
  { id: "world", label: "World" },
  { id: "local", label: "Local" },
  { id: "screen", label: "Screen" },
];

/** Where the gizmo stands and what rotation and scale turn about. */
export const ACTION_CENTERS: readonly { id: ActionCenter; label: string }[] = [
  { id: "selection", label: "Selection" },
  { id: "pivot", label: "Pivot" },
  { id: "individual", label: "Individual" },
  { id: "origin", label: "Origin" },
];

/** Snapping's steps to choose from: metres, degrees, scale. */
export const SNAP_STEPS = {
  move: [0.01, 0.05, 0.1, 0.25, 0.5, 1, 2, 5, 10],
  rotate: [1, 5, 10, 15, 22.5, 30, 45, 90],
  scale: [0.01, 0.05, 0.1, 0.25, 0.5, 1],
} as const;

/** A snap step as the toolbar shows it. */
export function snapLabel(kind: keyof typeof SNAP_STEPS, step: number): string {
  return kind === "move" ? `${step} m` : kind === "rotate" ? `${step}°` : `${step}`;
}

/** Full snapping options. */
export type Snap = Required<GizmoSnap>;

/** Full gizmo options, as the core's defaults have them. */
export interface Gizmo {
  tool: GizmoTool;
  space: GizmoSpace;
  center: ActionCenter;
  snap: Snap;
}

export const DEFAULT_SNAP: Snap = { move_on: false, move_step: 0.25, rotate_on: false, rotate_step: 15, scale_on: false, scale_step: 0.1 };

export const DEFAULT_GIZMO: Gizmo = { tool: "move", space: "world", center: "selection", snap: DEFAULT_SNAP };

/** The 3D lines a viewport draws over its picture, as the core's defaults have them. */
export type Show = Required<ViewportShow>;

export const DEFAULT_SHOW: Show = { grid: true, bounds: true, lights: false };

/** The Show menu's lines, in its order. */
export const SHOW_LINES: readonly { id: keyof Show; label: string }[] = [
  { id: "grid", label: "Grid" },
  { id: "bounds", label: "Selection bounds" },
  { id: "lights", label: "Lights" },
];

/** Lines from storage: a missing or unknown value is the default. */
export function showOptions(saved: unknown): Show {
  const o = (typeof saved === "object" && saved !== null ? saved : {}) as Partial<Record<keyof Show, unknown>>;
  const flag = (key: keyof Show) => (typeof o[key] === "boolean" ? (o[key] as boolean) : DEFAULT_SHOW[key]);
  return { grid: flag("grid"), bounds: flag("bounds"), lights: flag("lights") };
}

/** Options from storage or the core: unknown or missing values are the defaults. */
export function gizmoOptions(saved: unknown): Gizmo {
  const o = (typeof saved === "object" && saved !== null ? saved : {}) as Partial<Record<keyof GizmoOptions, unknown>>;
  const pick = <T extends string>(value: unknown, list: readonly { id: T }[], fallback: T): T =>
    list.find((e) => e.id === value)?.id ?? fallback;
  const snap = (typeof o.snap === "object" && o.snap !== null ? o.snap : {}) as Partial<Record<keyof Snap, unknown>>;
  const flag = (value: unknown, fallback: boolean) => (typeof value === "boolean" ? value : fallback);
  const step = (value: unknown, fallback: number) => (typeof value === "number" && Number.isFinite(value) && value > 0 ? value : fallback);
  return {
    tool: pick(o.tool, GIZMO_TOOLS, DEFAULT_GIZMO.tool),
    space: pick(o.space, GIZMO_SPACES, DEFAULT_GIZMO.space),
    center: pick(o.center, ACTION_CENTERS, DEFAULT_GIZMO.center),
    snap: {
      move_on: flag(snap.move_on, DEFAULT_SNAP.move_on),
      move_step: step(snap.move_step, DEFAULT_SNAP.move_step),
      rotate_on: flag(snap.rotate_on, DEFAULT_SNAP.rotate_on),
      rotate_step: step(snap.rotate_step, DEFAULT_SNAP.rotate_step),
      scale_on: flag(snap.scale_on, DEFAULT_SNAP.scale_on),
      scale_step: step(snap.scale_step, DEFAULT_SNAP.scale_step),
    },
  };
}
