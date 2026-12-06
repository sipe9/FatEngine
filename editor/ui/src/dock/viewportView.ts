// The viewport's view modes (the renderer's debug views, by their `--vgeo-debug` names) and
// its on-screen stats as lines of text. Plain functions, so Node tests them.

import type { ViewportStats } from "../../../schema/ipc";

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
