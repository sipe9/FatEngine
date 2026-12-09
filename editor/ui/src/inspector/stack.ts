// A material's layer stack as the Stack panel shows it (D-031): rows top layer first, as
// stacks are read, with the base last; and the moves that reorder layers.

import type { LayerPreviews, StackPreviews } from "../../../schema/ipc";
import type { Json } from "./controls.ts";

/** One row of the panel: a layer (by its index in the document's list) or the base. */
export interface StackRow {
  /** The layer's index in `layers` (bottom first), or `null` for the base. */
  index: number | null;
  name: string;
  /** What kind of source: "fill", "texture_set", "material"; "" for the base. */
  source: string;
  /** Opacity as a whole percent, for layers. */
  opacity: number | null;
  /** How many masks shape it. */
  masks: number;
  /** Its thumbnails, once baked. */
  previews: LayerPreviews | null;
}

function isObject(v: Json | undefined): v is { [key: string]: Json } {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

/** The material's layers, or none when it has no (well-formed) list. */
export function layersOf(root: Json): Json[] {
  return isObject(root) && Array.isArray(root.layers) ? root.layers : [];
}

/** The rows, top layer first and the base last. Thumbnails are used only when they are for
 *  as many layers as the document has (an answer to an older shape is dropped). */
export function stackRows(root: Json, previews: StackPreviews | null): StackRow[] {
  const layers = layersOf(root);
  const fits = previews !== null && previews.layers.length === layers.length;
  const rows: StackRow[] = layers.map((layer, i) => {
    const l = isObject(layer) ? layer : {};
    const source = isObject(l.source) && typeof l.source.type === "string" ? l.source.type : "";
    return {
      index: i,
      name: typeof l.name === "string" && l.name !== "" ? l.name : `Layer ${i}`,
      source,
      opacity: Math.round((typeof l.opacity === "number" ? l.opacity : 1) * 100),
      masks: Array.isArray(l.mask) ? l.mask.length : 0,
      previews: fits ? (previews.layers[i] ?? null) : null,
    };
  });
  rows.reverse();
  rows.push({ index: null, name: "Base", source: "", opacity: null, masks: 0, previews: null });
  return rows;
}

/** The layers with the one at `index` moved `delta` places up the stack (towards the top,
 *  a higher index) or down; `null` when it cannot move that way. */
export function moveLayer(layers: readonly Json[], index: number, delta: -1 | 1): Json[] | null {
  const to = index + delta;
  if (index < 0 || index >= layers.length || to < 0 || to >= layers.length) return null;
  const next = [...layers];
  const [moved] = next.splice(index, 1);
  next.splice(to, 0, moved as Json);
  return next;
}

/** The material's colour: the top layer's result, or the base's without layers. */
export function resultOf(previews: StackPreviews): string {
  return previews.layers.at(-1)?.after ?? previews.base;
}
