// The one table that says which kit control edits which kind of data. Every panel that edits
// schema data goes through `controlFor`, so a float with a range is the same slider
// everywhere, a colour the same swatch, and so on. Pure: tested under Node.

import type { FileEntry } from "../../../schema/ipc";
import type { AssetChoice } from "../kit/assets.ts";
import type { EnumDef, FieldDef, Hints, Schema, SchemaType, StructDef } from "./schema.ts";

export interface EnumChoice {
  value: string;
  doc?: string;
}

/** A variant of an internally tagged enum: its tag value and its fields, as a struct. */
export interface VariantChoice {
  name: string;
  doc?: string;
  def: StructDef;
}

export type Control =
  | { control: "checkbox" }
  | { control: "number"; integer: boolean; min?: number; max?: number; unit?: string }
  | { control: "slider"; integer: boolean; min: number; max: number; unit?: string }
  | {
      control: "vector";
      len: number;
      integer: boolean;
      min?: number;
      max?: number;
      unit?: string;
      decimals?: number;
      labels?: readonly string[];
    }
  | { control: "color"; len: number; max: number }
  /** A quaternion `[x, y, z, w]` shown and edited as degrees. */
  | { control: "rotation" }
  /** A direction `[x, y, z]`: X Y Z, a gizmo, azimuth and elevation. */
  | { control: "direction" }
  | { control: "text"; mono: boolean; readOnly: boolean; asset?: string }
  | { control: "enum"; options: EnumChoice[] }
  | { control: "struct"; name: string; def: StructDef }
  | { control: "tuple"; len: number; of: SchemaType }
  | { control: "list"; of: SchemaType }
  | { control: "map"; key: SchemaType; value: SchemaType; keys?: EnumChoice[] }
  /** An internally tagged enum: the variant picked by its `tag` field, then its fields. */
  | { control: "variant"; tag: string; variants: VariantChoice[] }
  /** No better control: the generic JSON tree. */
  | { control: "json" };

/** How a unit hint reads next to a number. */
const UNIT_SYMBOLS: Record<string, string> = { degrees: "°" };

/** A slider only suits a range a drag can cover; wider ranges get a clamped number field. */
export const SLIDER_SPAN = 100;

/** `T` from `Option<T>`, and whether the value may be left unset. */
export function unwrapOption(type: SchemaType, optional = false): { type: SchemaType; optional: boolean } {
  return type.kind === "option" ? unwrapOption(type.of, true) : { type, optional };
}

function enumChoices(def: EnumDef): EnumChoice[] | undefined {
  if (!def.variants.every((v) => v.kind === "unit")) return undefined;
  return def.variants.map((v) => (v.doc ? { value: v.name, doc: v.doc } : { value: v.name }));
}

/** The variants of an internally tagged enum of unit and struct variants. */
export function variantChoices(def: EnumDef): { tag: string; variants: VariantChoice[] } | undefined {
  const tag = def.tagging.tag;
  if (def.tagging.kind !== "internal" || tag === undefined) return undefined;
  if (!def.variants.every((v) => v.kind === "unit" || v.kind === "struct")) return undefined;
  return {
    tag,
    variants: def.variants.map((v) => ({
      name: v.name,
      ...(v.doc ? { doc: v.doc } : {}),
      def: { kind: "struct", doc: v.doc, closed: def.closed, fields: v.fields ?? [] },
    })),
  };
}

/** A valid starting value of one variant: its tag and its required fields. */
export function variantDefault(schema: Schema, tag: string, variant: VariantChoice, depth = 0, firstAsset?: FirstAsset): Json {
  const out: { [key: string]: Json } = { [tag]: variant.name };
  for (const f of variant.def.fields) {
    if (!f.optional) out[f.name] = defaultFor(schema, f.type, f.hints, depth + 1, firstAsset);
  }
  return out;
}

function isNumeric(type: SchemaType): type is { kind: "int"; bits: number; signed: boolean } | { kind: "float"; bits: number } {
  return type.kind === "int" || type.kind === "float";
}

/** The control for a value of `type` (options already unwrapped) with the field's hints. */
export function controlFor(schema: Schema, type: SchemaType, hints: Hints = {}): Control {
  const { min, max, unit, widget } = hints;
  const range = { ...(min === undefined ? {} : { min }), ...(max === undefined ? {} : { max }) };
  const units = unit === undefined ? {} : { unit: UNIT_SYMBOLS[unit] ?? unit };
  switch (type.kind) {
    case "bool":
      return { control: "checkbox" };
    case "int": {
      const floor = type.signed ? range : { ...range, min: Math.max(0, min ?? 0) };
      return { control: "number", integer: true, ...floor, ...units };
    }
    case "float":
      if (min !== undefined && max !== undefined && max > min && max - min <= SLIDER_SPAN) {
        return { control: "slider", integer: false, min, max, ...units };
      }
      return { control: "number", integer: false, ...range, ...units };
    case "string":
      return { control: "text", mono: type.format !== undefined, readOnly: type.format === "guid" };
    case "asset_ref":
      return { control: "text", mono: true, readOnly: false, asset: type.asset };
    case "array": {
      const numeric = isNumeric(type.of);
      if (numeric && widget === "color" && (type.len === 3 || type.len === 4)) {
        return { control: "color", len: type.len, max: max ?? 1 };
      }
      if (numeric && widget === "quaternion" && type.len === 4) return { control: "rotation" };
      if (numeric && widget === "direction" && type.len === 3) return { control: "direction" };
      if (numeric && type.len >= 2 && type.len <= 4) {
        return {
          control: "vector",
          len: type.len,
          integer: type.of.kind === "int",
          ...range,
          ...units,
        };
      }
      return { control: "tuple", len: type.len, of: type.of };
    }
    case "list":
      return { control: "list", of: type.of };
    case "map": {
      const keyDef = schema.types[type.key.kind === "named" ? type.key.name : ""];
      const keys = keyDef?.kind === "enum" ? enumChoices(keyDef) : undefined;
      return keys === undefined
        ? { control: "map", key: type.key, value: type.value }
        : { control: "map", key: type.key, value: type.value, keys };
    }
    case "option":
      return controlFor(schema, type.of, hints);
    case "named": {
      const def = schema.types[type.name];
      if (def?.kind === "struct") return { control: "struct", name: type.name, def };
      if (def?.kind !== "enum") return { control: "json" };
      const options = enumChoices(def);
      if (options !== undefined) return { control: "enum", options };
      const variants = variantChoices(def);
      return variants === undefined ? { control: "json" } : { control: "variant", ...variants };
    }
  }
}

/** The assets a reference of `kind` can point at: the content files whose format is
 *  `fe.<kind>` (every asset kind names its format so), with a GUID; `null` while listing. */
export function assetChoices(files: readonly FileEntry[] | null, kind: string): AssetChoice[] | null {
  if (files === null) return null;
  // Anything that takes a material takes a material instance (D-031).
  const formats = kind === "material" ? ["fe.material", "fe.material_instance"] : [`fe.${kind}`];
  return files.flatMap((f) => (typeof f.format === "string" && formats.includes(f.format) && f.guid ? [{ guid: f.guid, name: f.name }] : []));
}

/** Fields the user must not change from the inspector: the format id says what the file is. */
const READ_ONLY_FIELDS = new Set(["format"]);

/** The control for a struct field: its type and hints, with the few fixed exceptions. */
export function fieldControl(schema: Schema, field: FieldDef): Control {
  const { type } = unwrapOption(field.type, field.optional);
  const control = controlFor(schema, type, field.hints);
  if (READ_ONLY_FIELDS.has(field.name) && control.control === "text") {
    return { ...control, mono: true, readOnly: true };
  }
  return control;
}

/** A struct's fields in display order: uncategorized first, then each category in the order
 *  it first appears. */
export function groupFields(def: StructDef): { category?: string; fields: FieldDef[] }[] {
  const plain: FieldDef[] = [];
  const groups = new Map<string, FieldDef[]>();
  for (const f of def.fields) {
    const c = f.hints?.category;
    if (c === undefined) plain.push(f);
    else groups.set(c, [...(groups.get(c) ?? []), f]);
  }
  const out: { category?: string; fields: FieldDef[] }[] = [];
  if (plain.length > 0) out.push({ fields: plain });
  for (const [category, fields] of groups) out.push({ category, fields });
  return out;
}

export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };

/** The first asset of a kind (its GUID), for references in new values; `undefined`: none. */
export type FirstAsset = (kind: string) => string | undefined;

/** A valid starting value for `type` (what "Add" puts in): the range's nearest point to zero,
 *  white for colours, the first variant, required struct fields only, references to
 *  `firstAsset` of their kind (an empty reference is no GUID, so the core would refuse it).
 *  The core still checks it against the cooker's rules. */
export function defaultFor(schema: Schema, type: SchemaType, hints: Hints = {}, depth = 0, firstAsset?: FirstAsset): Json {
  const nearZero = () => Math.min(hints.max ?? 0, Math.max(hints.min ?? 0, 0));
  switch (type.kind) {
    case "bool":
      return false;
    case "int":
      return Math.round(nearZero());
    case "float":
      return nearZero();
    case "string":
      return type.format === "guid" ? crypto.randomUUID() : "";
    case "asset_ref":
      return firstAsset?.(type.asset) ?? "";
    case "array":
      if (hints.widget === "color") return Array.from({ length: type.len }, () => hints.max ?? 1);
      if (hints.widget === "quaternion" && type.len === 4) return [0, 0, 0, 1];
      if (hints.widget === "direction" && type.len === 3) return [0, -1, 0];
      return Array.from({ length: type.len }, () => defaultFor(schema, type.of, hints, depth + 1, firstAsset));
    case "list":
      return [];
    case "map":
      return {};
    case "option":
      return defaultFor(schema, type.of, hints, depth, firstAsset);
    case "named": {
      const def = schema.types[type.name];
      if (def === undefined || depth > 16) return null;
      if (def.kind === "enum") {
        const variants = variantChoices(def);
        const first = variants?.variants[0];
        if (variants !== undefined && first !== undefined) return variantDefault(schema, variants.tag, first, depth, firstAsset);
        return def.variants[0]?.name ?? null;
      }
      const out: { [key: string]: Json } = {};
      for (const f of def.fields) {
        if (!f.optional) out[f.name] = defaultFor(schema, f.type, f.hints, depth + 1, firstAsset);
      }
      return out;
    }
  }
}

/** Words written in capitals in labels. */
const ACRONYMS = new Set(["uv", "uv0", "uv1", "ev", "ev100", "guid", "id", "lod", "rgb", "hdr", "ior"]);

/** A field name as a label: `sun_angle_degrees` reads "Sun angle degrees", `uv` "UV". */
export function labelOf(name: string): string {
  const words = name.split("_").filter((w) => w !== "");
  return words
    .map((w, i) => (ACRONYMS.has(w) ? w.toUpperCase() : i === 0 ? w.charAt(0).toUpperCase() + w.slice(1) : w))
    .join(" ");
}

/** What "Add" puts in: the schema's default, else a valid starting value. */
export function fieldDefault(schema: Schema, field: FieldDef, type: SchemaType, firstAsset?: FirstAsset): Json {
  return field.default !== undefined ? (field.default as Json) : defaultFor(schema, type, field.hints, 0, firstAsset);
}

/** Equal as JSON (key order ignored). */
export function sameJson(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const ka = Object.keys(a);
  const kb = Object.keys(b);
  return ka.length === kb.length && ka.every((k) => sameJson((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]));
}

/** Whether a property belongs in the inspector's search results for `needle` (lower case):
 *  its label, field name or doc contains it, or something inside it does (a struct's fields,
 *  a list's items, a map's keys and values; for a value not set, what it would hold). */
export function matchesSearch(schema: Schema, words: string, type: SchemaType, value: unknown, needle: string, depth = 0): boolean {
  if (needle === "" || words.toLowerCase().includes(needle)) return true;
  if (depth > 24) return false;
  const inner = unwrapOption(type).type;
  if (inner.kind === "named") {
    const def = schema.types[inner.name];
    if (def?.kind !== "struct") return false;
    const object = typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Record<string, unknown>) : {};
    return def.fields.some((f) => matchesSearch(schema, fieldWords(f), f.type, object[f.name], needle, depth + 1));
  }
  if (inner.kind === "list") {
    const items = Array.isArray(value) ? value : [];
    return items.some((v) => matchesSearch(schema, "", inner.of, v, needle, depth + 1));
  }
  if (inner.kind === "map") {
    const entries = typeof value === "object" && value !== null ? Object.entries(value) : [];
    return entries.some(([k, v]) => matchesSearch(schema, `${labelOf(k)} ${k}`, inner.value, v, needle, depth + 1));
  }
  return false;
}

/** What the search looks in for a field: its label, its name and its doc. */
export function fieldWords(field: FieldDef): string {
  return `${labelOf(field.name)} ${field.name} ${field.doc}`;
}
