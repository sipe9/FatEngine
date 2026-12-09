// Where the viewports are, for the core (`viewports` requests): the host renders each one in
// a composition visual under the page, so the page leaves a transparent hole and tells the
// host where it is. Panels register their hole's element; every animation frame the places
// are measured, and when anything moved (a dock drag, a resize, a tab switch) the whole list
// goes to the core. So do the places of what the page shows over viewports (popups marked
// `data-fe-overlay`, floating dock panels): the host routes input there to the page.

import type { PageRect, ViewportRect } from "../../schema/ipc";
import { drawnBox } from "./dock/place.ts";
import { DEFAULT_GIZMO, DEFAULT_SHOW, type Gizmo, type Show } from "./dock/viewportView.ts";
import type { Client } from "./ipc/client.ts";

/** How a viewport renders, as the UI chose it (see `ViewportRect`). */
export interface ViewOptions {
  debug_view: string;
  realtime: boolean;
  stats: boolean;
  gizmo: Gizmo;
  show: Show;
  /** Game view (G in the viewport): no lines, gizmo or outlines. Not kept between sessions. */
  game_view: boolean;
}

export const DEFAULT_VIEW: ViewOptions = { debug_view: "", realtime: false, stats: false, gizmo: DEFAULT_GIZMO, show: DEFAULT_SHOW, game_view: false };

interface Entry {
  element: HTMLElement;
  doc: number | null;
  view: ViewOptions;
}

const entries = new Map<string, Entry>();
let client: Client | null = null;
let sent = "";
let frame = 0;

/** The client the layout goes to (set once the core has said welcome). */
export function setViewportClient(c: Client | null) {
  client = c;
  sent = "";
  schedule();
}

/** Shows a viewport over `element`'s box, showing map document `doc` as `view` says. */
export function registerViewport(id: string, element: HTMLElement, doc: number | null, view: ViewOptions = DEFAULT_VIEW) {
  entries.set(id, { element, doc, view });
  schedule();
}

export function unregisterViewport(id: string) {
  entries.delete(id);
  schedule();
}

/** The places as the core takes them; a hidden element has width and height 0. Hidden means
 * no box, or `visibility: hidden`: dockview hides the viewport that way under another tab of
 * its group (it stays mounted), and the host gives the mouse in a viewport's place to the
 * viewport, so a hidden one there would take the input of the panel shown over it. */
export function measure(list: ReadonlyMap<string, Entry>): ViewportRect[] {
  return [...list].map(([id, { element, doc, view }]) => {
    const r = drawnBox(element);
    return { id, doc, x: r?.left ?? 0, y: r?.top ?? 0, width: r?.width ?? 0, height: r?.height ?? 0, ...view };
  });
}

/** What the page shows over viewports: marked popups and dockview's floating groups. */
const OVERLAYS = "[data-fe-overlay], .dv-resize-container";

export function measureOccluders(root: ParentNode): PageRect[] {
  return [...root.querySelectorAll(OVERLAYS)].flatMap((e) => {
    // Hidden ones (the rest of the page, under a fullscreen viewport) cover nothing.
    const r = drawnBox(e);
    return r === null ? [] : [{ x: r.left, y: r.top, width: r.width, height: r.height }];
  });
}

function schedule() {
  if (frame === 0) frame = requestAnimationFrame(tick);
}

function tick() {
  frame = 0;
  if (client !== null) {
    const viewports = measure(entries);
    const occluders = measureOccluders(document);
    const dpr = window.devicePixelRatio;
    const text = JSON.stringify({ dpr, viewports, occluders });
    if (text !== sent) {
      sent = text;
      client.request({ type: "viewports", dpr, viewports, occluders }).catch(() => {
        // The core reports refused requests through the client's error listener.
        sent = "";
      });
    }
  }
  // Keep measuring while any viewport is mounted: layout changes move holes without events.
  if (entries.size > 0) schedule();
}
