// What the dock holds, kept pure so it is tested under Node: the fixed panels, one panel per
// open document that is not a map (maps show in the Viewport, Outliner and Details), and how
// the panels follow the core's list of open documents (the core is the source of truth: a
// document panel opens when the core opens the document and closes when the core closes it,
// never the other way round).

/** The fixed panels: always present, not closable; in the order the default layout adds them. */
export const FIXED_PANELS = [
  { id: "viewport", title: "Viewport" },
  { id: "outliner", title: "Outliner" },
  { id: "details", title: "Details" },
  { id: "content", title: "Content" },
  { id: "log", title: "Output Log" },
] as const;

export type FixedPanelId = (typeof FIXED_PANELS)[number]["id"];

const DOC_PREFIX = "doc:";

export function docPanelId(doc: number): string {
  return `${DOC_PREFIX}${doc}`;
}

/** The document a panel shows, or null for the fixed panels. */
export function docOfPanel(id: string): number | null {
  if (!id.startsWith(DOC_PREFIX)) return null;
  const n = Number(id.slice(DOC_PREFIX.length));
  return Number.isInteger(n) ? n : null;
}

/** The panels to add and remove so the dock shows exactly `docs` (and every fixed panel). */
export function reconcile(panelIds: readonly string[], docs: readonly number[]): { add: number[]; remove: string[]; addFixed: FixedPanelId[] } {
  const wanted = new Set(docs);
  const shown = new Set<number>();
  const remove: string[] = [];
  for (const id of panelIds) {
    const doc = docOfPanel(id);
    if (doc === null) {
      if (!FIXED_PANELS.some((p) => p.id === id)) remove.push(id);
    } else if (wanted.has(doc) && !shown.has(doc)) {
      shown.add(doc);
    } else {
      remove.push(id);
    }
  }
  const present = new Set(panelIds);
  return {
    add: docs.filter((d) => !shown.has(d)),
    remove,
    addFixed: FIXED_PANELS.map((p) => p.id).filter((id) => !present.has(id)),
  };
}

/** Where the saved layout lives (the WebView2 profile keeps it across runs). */
export const LAYOUT_KEY = "fe:dock-layout:v3";

/** The default layout's sizes in CSS pixels: the right column's width and the bottom row's
 *  height, each at most this share of the dock. */
export const DEFAULT_SIZES = { right: 420, rightShare: 0.4, bottom: 260, bottomShare: 0.35 } as const;

/** A map document: it shows in the Viewport, Outliner and Details rather than a panel. */
export function isMap(file: string): boolean {
  return file.toLowerCase().endsWith(".fmap");
}

/** Reads the saved layout; null when there is none or it does not parse. */
export function loadLayout(storage: Pick<Storage, "getItem">): unknown {
  try {
    const raw = storage.getItem(LAYOUT_KEY);
    return raw === null ? null : (JSON.parse(raw) as unknown);
  } catch {
    return null;
  }
}
