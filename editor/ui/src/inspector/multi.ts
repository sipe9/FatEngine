// Editing several objects at once: which selected items share a type, what their fields show
// together (one value, or mixed), the edits that set a field on all of them, and how clicks
// change the selection. Pure: tested under Node.

import { quaternionFromDegrees, shownDegrees } from "../kit/rotation.ts";
import { childPointer } from "../text.ts";
import { type Json, sameJson } from "./controls.ts";
import type { FieldDef, Schema, SchemaType, StructDef, TypeDef } from "./schema.ts";

/** The keys of a JSON Pointer ("" is the root). */
export function pointerKeys(path: string): string[] {
  if (path === "") return [];
  return path
    .slice(1)
    .split("/")
    .map((k) => k.replaceAll("~1", "/").replaceAll("~0", "~"));
}

/** The JSON value at `path`, or undefined. */
export function valueAt(root: Json, path: string): Json | undefined {
  let at: Json | undefined = root;
  for (const key of pointerKeys(path)) {
    if (Array.isArray(at)) at = at[Number(key)];
    else if (at !== null && typeof at === "object") at = at[key];
    else return undefined;
  }
  return at;
}

/** The schema type at `path` under a document whose root type is `root` (options unwrapped
 *  along the way), or undefined where the schema says nothing. */
export function typeAt(schema: Schema, root: StructDef, path: string): SchemaType | undefined {
  let type: SchemaType | undefined;
  let struct: StructDef | undefined = root;
  for (const key of pointerKeys(path)) {
    if (struct !== undefined) {
      type = struct.fields.find((f) => f.name === key)?.type;
    } else if (type?.kind === "list" || type?.kind === "array") {
      type = type.of;
    } else if (type?.kind === "map") {
      type = type.value;
    } else {
      return undefined;
    }
    while (type?.kind === "option") type = type.of;
    const def: TypeDef | undefined = type?.kind === "named" ? schema.types[type.name] : undefined;
    struct = def?.kind === "struct" ? def : undefined;
    if (type === undefined) return undefined;
  }
  return type;
}

/** What a multi-selection in one document is: two or more items of one struct type (which
 *  can be edited together), or of several types (which cannot). */
export type Group =
  | { kind: "same"; name: string; def: StructDef; paths: string[] }
  | { kind: "mixed"; names: string[] };

export function groupOf(schema: Schema, root: StructDef, paths: readonly string[]): Group | null {
  if (paths.length < 2) return null;
  const names = paths.map((p) => {
    const t = typeAt(schema, root, p);
    return t?.kind === "named" && schema.types[t.name]?.kind === "struct" ? t.name : "?";
  });
  const first = names[0] ?? "?";
  const def = schema.types[first];
  if (first !== "?" && names.every((n) => n === first) && def?.kind === "struct") {
    return { kind: "same", name: first, def, paths: [...paths] };
  }
  return { kind: "mixed", names: [...new Set(names)].sort() };
}

/** A field over several objects: each object's value (a missing field reads as its
 *  default), the value to show, and whether they disagree. `axes` marks the numbers of an
 *  array that disagree (so one axis can be edited without touching the others). */
export interface Merged {
  values: (Json | undefined)[];
  value: Json | undefined;
  mixed: boolean;
  axes?: boolean[];
}

export function merge(field: FieldDef, objects: readonly Json[]): Merged {
  const values = objects.map((o) => {
    const v = o !== null && typeof o === "object" && !Array.isArray(o) ? o[field.name] : undefined;
    return v === undefined || v === null ? (field.default as Json | undefined) : v;
  });
  const first = values[0];
  if (values.every((v) => sameJson(v, first))) return { values, value: first, mixed: false };
  const arrays = values.every((v) => Array.isArray(v) && v.every((n) => typeof n === "number"));
  if (arrays && first !== undefined && Array.isArray(first) && values.every((v) => (v as Json[]).length === first.length)) {
    return { values, value: first, mixed: true, axes: axesThatDiffer(values as number[][]) };
  }
  return { values, value: first ?? values.find((v) => v !== undefined), mixed: true };
}

function axesThatDiffer(arrays: readonly (readonly number[])[]): boolean[] {
  const first = arrays[0] ?? [];
  return first.map((n, i) => arrays.some((a) => a[i] !== n));
}

/** Rotations (quaternions) over several objects, as the X Y Z degrees the inspector shows:
 *  per axis of those degrees, whether they disagree. */
export function mergeDegrees(merged: Merged): { degrees: number[]; axes: boolean[] } {
  const degrees = merged.values.map((q) => shownDegrees(isNumbers(q, 4) ? q : [0, 0, 0, 1], null));
  return { degrees: degrees[0] ?? [0, 0, 0], axes: axesThatDiffer(degrees) };
}

function isNumbers(v: Json | undefined, len: number): v is number[] {
  return Array.isArray(v) && v.length === len && v.every((n) => typeof n === "number");
}

/** One edit of a `doc.set_many` command. */
export interface SetEdit {
  doc: number;
  path: string;
  value: Json;
}

/** Sets `field` to `value` on every object. */
export function setOnAll(doc: number, paths: readonly string[], field: string, value: Json): SetEdit[] {
  return paths.map((p) => ({ doc, path: childPointer(p, field), value }));
}

/** Sets one `axis` of an array field to `n` on every object, each keeping its other axes (an
 *  object without the field starts from `shown`). The whole array is written, so a field
 *  that was missing is added. */
export function setAxisOnAll(
  doc: number,
  paths: readonly string[],
  field: string,
  merged: Merged,
  axis: number,
  n: number,
): SetEdit[] {
  const shown = Array.isArray(merged.value) ? merged.value : [];
  return paths.map((p, i) => {
    const old = merged.values[i];
    const value = (Array.isArray(old) ? old : shown).map((v, j) => (j === axis ? n : v));
    return { doc, path: childPointer(p, field), value };
  });
}

/** Sets one axis of a rotation's X Y Z degrees on every object, each keeping its other two. */
export function setDegreeOnAll(
  doc: number,
  paths: readonly string[],
  field: string,
  merged: Merged,
  axis: number,
  degrees: number,
): SetEdit[] {
  return paths.map((p, i) => {
    const q = merged.values[i];
    const own = shownDegrees(isNumbers(q, 4) ? q : [0, 0, 0, 1], null).map((d, j) => (j === axis ? degrees : d));
    return { doc, path: childPointer(p, field), value: quaternionFromDegrees(own) };
  });
}

/** How a click selects: replace, add or take out one, or the run from the last one. */
export type SelectMode = "single" | "toggle" | "range";

/** The selection (paths in one document, the last the primary one) after a click on `path`.
 *  A range runs between siblings of one list, from the primary item; otherwise it acts as a
 *  single click. */
export function nextSelection(current: readonly string[], path: string, mode: SelectMode): string[] {
  if (mode === "toggle") {
    return current.includes(path) ? current.filter((p) => p !== path) : [...current, path];
  }
  const anchor = current.at(-1);
  if (mode === "range" && anchor !== undefined && anchor !== path) {
    const a = pointerKeys(anchor);
    const b = pointerKeys(path);
    const parent = a.slice(0, -1);
    const [from, to] = [Number(a.at(-1)), Number(b.at(-1))];
    const siblings = a.length === b.length && parent.every((k, i) => k === b[i]);
    if (siblings && Number.isInteger(from) && Number.isInteger(to)) {
      const base = parent.reduce((p: string, k) => childPointer(p, k), "");
      const step = from <= to ? 1 : -1;
      const run: string[] = [];
      for (let i = from; i !== to + step; i += step) run.push(childPointer(base, i));
      return run;
    }
  }
  return [path];
}

/** The selection mode a click's modifier keys ask for. */
export function modeOf(e: { ctrlKey: boolean; metaKey: boolean; shiftKey: boolean }): SelectMode {
  if (e.shiftKey) return "range";
  return e.ctrlKey || e.metaKey ? "toggle" : "single";
}
