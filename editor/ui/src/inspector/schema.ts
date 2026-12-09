// The shape of editor/schema/assets.schema.json (format "fe.reflect_schema", written by
// fe_reflect from the cooker's intermediate formats, D-029): what the inspector reads to
// choose a control for each field.

export type SchemaType =
  | { kind: "bool" }
  | { kind: "int"; bits: number; signed: boolean }
  | { kind: "float"; bits: number }
  | { kind: "string"; format?: string }
  | { kind: "array"; len: number; of: SchemaType }
  | { kind: "list"; of: SchemaType }
  | { kind: "map"; key: SchemaType; value: SchemaType }
  | { kind: "option"; of: SchemaType }
  | { kind: "named"; name: string }
  | { kind: "asset_ref"; asset: string };

/** Presentation hints from the Rust attributes (`#[reflect(min = 0, unit = "m")]`, ...). */
export interface Hints {
  min?: number;
  max?: number;
  unit?: string;
  /** "color", "direction", "quaternion" (stored `[x, y, z, w]`, shown as degrees) or "euler"
   *  (degrees `[x, y, z]`, kept as typed). */
  widget?: string;
  /** Groups a struct's fields under a sub-heading. */
  category?: string;
}

export interface FieldDef {
  name: string;
  doc: string;
  /** The field may be absent (an `Option`, or a default the file may leave out). */
  optional: boolean;
  type: SchemaType;
  hints?: Hints;
  /** What serde fills in when the field is missing (absent for an `Option`, whose default is
   *  unset). */
  default?: unknown;
}

export interface StructDef {
  kind: "struct";
  doc: string;
  /** Unknown fields are refused. */
  closed: boolean;
  fields: FieldDef[];
}

export interface VariantDef {
  name: string;
  doc: string;
  /** `unit`, or `struct` with `fields` (written beside the tag, internally tagged enums). */
  kind: string;
  fields?: FieldDef[];
}

export interface EnumDef {
  kind: "enum";
  doc: string;
  closed: boolean;
  /** `external` (unit variants as strings) or `internal` with the `tag` field. */
  tagging: { kind: string; tag?: string };
  variants: VariantDef[];
}

export type TypeDef = StructDef | EnumDef;

export interface Schema {
  format: string;
  version: number;
  /** Format id (the document's `format` field) to its root type's name. */
  roots: Record<string, string>;
  types: Record<string, TypeDef>;
}

/** The definition a named type refers to. */
export function lookup(schema: Schema, type: SchemaType): TypeDef | undefined {
  return type.kind === "named" ? schema.types[type.name] : undefined;
}

/** The root type of a document, from its `format` field. */
export function rootOf(schema: Schema, root: unknown): StructDef | undefined {
  if (typeof root !== "object" || root === null || Array.isArray(root)) return undefined;
  const format = (root as Record<string, unknown>).format;
  if (typeof format !== "string") return undefined;
  const name = schema.roots[format];
  const def = name === undefined ? undefined : schema.types[name];
  return def?.kind === "struct" ? def : undefined;
}
