// What an asset reference field offers and shows: assets by name, found by GUID. Plain
// functions, so Node tests them; AssetField draws them.

/** An asset a reference can point at. */
export interface AssetChoice {
  guid: string;
  /** Content-relative name with folders (`Meshes/Helmet.fmesh`). */
  name: string;
}

/** How an asset reads in a field: its file name without the extension, and its folder. */
export function assetLabel(name: string): { label: string; folder: string } {
  const slash = name.lastIndexOf("/");
  const file = name.slice(slash + 1);
  const dot = file.lastIndexOf(".");
  return { label: dot > 0 ? file.slice(0, dot) : file, folder: slash < 0 ? "" : name.slice(0, slash) };
}

/** The choices whose name holds every word of `needle` (any case, any order), by name. */
export function filterAssets(choices: readonly AssetChoice[], needle: string): AssetChoice[] {
  const words = needle.toLowerCase().split(/\s+/).filter((w) => w !== "");
  return choices
    .filter((c) => words.every((w) => c.name.toLowerCase().includes(w)))
    .sort((a, b) => a.name.localeCompare(b.name));
}

const GUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** Text that is a hyphenated GUID (what a reference holds), lower-cased; else null. */
export function asGuid(text: string): string | null {
  const t = text.trim();
  return GUID.test(t) ? t.toLowerCase() : null;
}

/** What a reference field shows for `guid`: the asset, nothing set, a GUID no asset has, or
 *  (while the list is loading) just the GUID. */
export type Resolved =
  | { kind: "asset"; choice: AssetChoice }
  | { kind: "none" }
  | { kind: "missing"; guid: string }
  | { kind: "unknown"; guid: string };

export function resolveAsset(guid: string, choices: readonly AssetChoice[] | null): Resolved {
  if (guid === "" || /^0{8}-0{4}-0{4}-0{4}-0{12}$/.test(guid)) return { kind: "none" };
  if (choices === null) return { kind: "unknown", guid };
  const g = guid.toLowerCase();
  const choice = choices.find((c) => c.guid.toLowerCase() === g);
  return choice === undefined ? { kind: "missing", guid } : { kind: "asset", choice };
}
