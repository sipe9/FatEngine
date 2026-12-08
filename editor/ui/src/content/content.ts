// The content browser's model of the content folder: kinds of asset (by extension), the
// folder tree, a folder's items, search and the kind filter, fresh names, and the starter
// documents of new assets. Plain functions over the `files` reply, so Node tests them.

import type { FileEntry, JsonValue } from "../../../schema/ipc";

export type KindId = "map" | "scene" | "material" | "material_instance" | "mesh" | "texture" | "font" | "shader" | "other";

export interface Kind {
  id: KindId;
  label: string;
  /** The filter's label. */
  plural: string;
  /** The tile's colour bar and icon tint: muted, told apart by hue. */
  color: string;
  /** A 16 px line icon. */
  icon: string;
}

export const KINDS: readonly Kind[] = [
  { id: "map", label: "Map", plural: "Maps", color: "#c98a3c", icon: "M2.5 4l3.5-1.5 4 1.5 3.5-1.5v9.5l-3.5 1.5-4-1.5-3.5 1.5zM6 2.5v9.5M10 4v9.5" },
  { id: "scene", label: "Scene", plural: "Scenes", color: "#5f9fd6", icon: "M8 2.5l5 2.75v5.5L8 13.5l-5-2.75v-5.5zM3 5.25L8 8l5-2.75M8 8v5.5" },
  { id: "material", label: "Material", plural: "Materials", color: "#7cb35a", icon: "M8 2.5a5.5 5.5 0 1 0 0 11 5.5 5.5 0 1 0 0-11M4 6.5c2 1.2 6 1.2 8 0" },
  { id: "material_instance", label: "Material instance", plural: "Material instances", color: "#7cb35a", icon: "M8 2.5a5.5 5.5 0 1 0 0 11 5.5 5.5 0 1 0 0-11M8 5.5v5M5.5 8h5" },
  { id: "mesh", label: "Mesh", plural: "Meshes", color: "#4fb3a6", icon: "M2.5 12.5l5.5-9 5.5 9zM8 3.5v9M5.25 8h5.5" },
  { id: "texture", label: "Texture", plural: "Textures", color: "#c06a8e", icon: "M2.5 2.5h11v11h-11zM2.5 11l3.5-3.5 3 3 2-2 2.5 2.5M10.5 5.5a1 1 0 1 0 0 .01" },
  { id: "font", label: "Font", plural: "Fonts", color: "#a58bd1", icon: "M4 13l4-10 4 10M5.6 9h4.8" },
  { id: "shader", label: "Shader", plural: "Shaders", color: "#d1c25a", icon: "M5.5 4L2.5 8l3 4M10.5 4l3 4-3 4M9 3l-2 10" },
  { id: "other", label: "Asset", plural: "Other", color: "#8f8f8f", icon: "M4 2.5h5l3 3v8H4zM9 2.5v3h3" },
];

const BY_EXTENSION: Record<string, KindId> = {
  fmap: "map",
  fscene: "scene",
  fmat: "material",
  fmi: "material_instance",
  fmesh: "mesh",
  ftex: "texture",
  ffont: "font",
  fshader: "shader",
};

export function kindOf(name: string): Kind {
  const ext = name.slice(name.lastIndexOf(".") + 1).toLowerCase();
  const id = BY_EXTENSION[ext] ?? "other";
  return KINDS.find((k) => k.id === id) ?? (KINDS[KINDS.length - 1] as Kind);
}

/** The last part of a name ("Maps/Boot.fmap": "Boot.fmap"). */
export function baseOf(name: string): string {
  return name.slice(name.lastIndexOf("/") + 1);
}

/** The folder holding a name ("" at the top). */
export function parentOf(name: string): string {
  const slash = name.lastIndexOf("/");
  return slash < 0 ? "" : name.slice(0, slash);
}

/** A file name without its extension. */
export function stemOf(name: string): string {
  const base = baseOf(name);
  const dot = base.lastIndexOf(".");
  return dot > 0 ? base.slice(0, dot) : base;
}

export function extensionOf(name: string): string {
  const base = baseOf(name);
  const dot = base.lastIndexOf(".");
  return dot > 0 ? base.slice(dot + 1) : "";
}

export function join(folder: string, base: string): string {
  return folder === "" ? base : `${folder}/${base}`;
}

/** The folders directly inside `parent`, by name. */
export function childFolders(folders: readonly string[], parent: string): string[] {
  return folders.filter((f) => parentOf(f) === parent).sort((a, b) => baseOf(a).localeCompare(baseOf(b)));
}

/** `folder` and every folder above it, top first ("" not included). */
export function ancestors(folder: string): string[] {
  if (folder === "") return [];
  const parts = folder.split("/");
  return parts.map((_, i) => parts.slice(0, i + 1).join("/"));
}

/** What a folder shows: its subfolders and files, or with a search every file and folder
 *  anywhere whose name contains it. Files of kinds in `hidden` are left out. */
export interface Items {
  folders: string[];
  files: FileEntry[];
}

export function itemsOf(
  files: readonly FileEntry[],
  folders: readonly string[],
  folder: string,
  search: string,
  hidden: ReadonlySet<KindId>,
): Items {
  const needle = search.trim().toLowerCase();
  const shows = (f: FileEntry) => !hidden.has(kindOf(f.name).id);
  const byName = (a: FileEntry, b: FileEntry) => baseOf(a.name).localeCompare(baseOf(b.name));
  if (needle !== "") {
    return {
      folders: folders.filter((f) => baseOf(f).toLowerCase().includes(needle)).sort((a, b) => a.localeCompare(b)),
      files: files.filter((f) => shows(f) && baseOf(f.name).toLowerCase().includes(needle)).sort(byName),
    };
  }
  return {
    folders: childFolders(folders, folder),
    files: files.filter((f) => shows(f) && parentOf(f.name) === folder).sort(byName),
  };
}

/** A name in `folder` not in `taken`: `base.ext`, then `base 2.ext`, ... (`ext` "" for a
 *  folder). */
export function freshName(taken: ReadonlySet<string>, folder: string, base: string, ext = ""): string {
  const dotted = ext === "" ? "" : `.${ext}`;
  for (let i = 1; ; i++) {
    const name = join(folder, `${i === 1 ? base : `${base} ${i}`}${dotted}`);
    if (!taken.has(name.toLowerCase())) return name;
  }
}

/** Every file and folder name, lower case (Windows names ignore case). */
export function takenNames(files: readonly FileEntry[], folders: readonly string[]): Set<string> {
  return new Set([...files.map((f) => f.name.toLowerCase()), ...folders.map((f) => f.toLowerCase())]);
}

/** Why `text` cannot name a file or folder (`null`: it can). */
export function badName(text: string): string | null {
  const t = text.trim();
  if (t === "") return "A name cannot be empty";
  if (t === "." || t === "..") return "Not a name";
  if (/[<>:"/\\|?*]/.test(t) || [...t].some((c) => c.charCodeAt(0) < 32)) return 'A name cannot hold < > : " / \\ | ? *';
  if (t.endsWith(".")) return "A name cannot end with a dot";
  return null;
}

/** The new name for renaming `name` to `text`: the same folder and extension. */
export function renamed(name: string, text: string, isFolder: boolean): string {
  const ext = isFolder ? "" : extensionOf(name);
  const base = text.trim();
  const keep = ext !== "" && !base.toLowerCase().endsWith(`.${ext.toLowerCase()}`);
  return join(parentOf(name), keep ? `${base}.${ext}` : base);
}

/** Where moving `names` into `folder` is allowed: not into themselves, not where they are. */
export function canMoveInto(names: readonly string[], folder: string): boolean {
  return names.length > 0 && names.every((n) => parentOf(n) !== folder && folder !== n && !folder.startsWith(`${n}/`));
}

/** The kinds Add creates, with their extension and starter document (the core sets the
 *  `guid` and the `name`). */
export const NEW_ASSETS: readonly { kind: KindId; base: string; ext: string; root: JsonValue }[] = [
  {
    kind: "map",
    base: "New Map",
    ext: "fmap",
    root: { format: "fe.map", schema_version: 2, guid: "", name: "", settings: { clear_color: [0.05, 0.07, 0.1] } },
  },
  {
    kind: "material",
    base: "New Material",
    ext: "fmat",
    root: {
      format: "fe.material",
      schema_version: 1,
      guid: "",
      name: "",
      base_color: [0.8, 0.8, 0.8, 1],
      metallic: 0,
      roughness: 0.5,
      emissive: [0, 0, 0],
      alpha_mode: "opaque",
      alpha_cutoff: 0.5,
      double_sided: false,
      textures: {},
    },
  },
  {
    kind: "scene",
    base: "New Scene",
    ext: "fscene",
    root: { format: "fe.scene", schema_version: 1, guid: "", name: "", nodes: [] },
  },
];

/** A new instance of `material` (a `.fmat` with its GUID, D-031): a `.fmi` beside it that
 *  overrides nothing yet. An instance of an instance is a duplicate of it (same parent, same
 *  overrides). */
export function newInstance(material: FileEntry): { base: string; ext: string; root: JsonValue } | undefined {
  if (extensionOf(material.name).toLowerCase() !== "fmat" || !material.guid) return undefined;
  return {
    base: `${stemOf(material.name)} Instance`,
    ext: "fmi",
    root: { format: "fe.material_instance", schema_version: 1, guid: "", name: "", parent: material.guid },
  };
}

/** The files a move or rename (`[old name, new name]`, of files or folders) or a delete
 *  (`[old name, null]`) touched: each one's path in `before` and in `after` (`null`: gone). */
export function movedPaths(
  before: readonly FileEntry[],
  after: readonly FileEntry[],
  moves: readonly [string, string | null][],
): [string, string | null][] {
  const byName = new Map(after.map((f) => [f.name, f.path]));
  const out: [string, string | null][] = [];
  for (const f of before) {
    const move = moves.find(([from]) => f.name === from || f.name.startsWith(`${from}/`));
    if (move === undefined) continue;
    const [from, to] = move;
    const name = to === null ? null : to + f.name.slice(from.length);
    out.push([f.path, name === null ? null : (byName.get(name) ?? null)]);
  }
  return out;
}
