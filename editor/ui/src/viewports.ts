// Where the viewports are, for the core (`viewports` requests): the host renders each one in
// a composition visual under the page, so the page leaves a transparent hole and tells the
// host where it is. Panels register their hole's element; every animation frame the places
// are measured, and when anything moved (a dock drag, a resize, a tab switch) the whole list
// goes to the core.

import type { ViewportRect } from "../../schema/ipc";
import type { Client } from "./ipc/client.ts";

interface Entry {
  element: HTMLElement;
  doc: number | null;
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

/** Shows a viewport over `element`'s box, showing map document `doc`. */
export function registerViewport(id: string, element: HTMLElement, doc: number | null) {
  entries.set(id, { element, doc });
  schedule();
}

export function unregisterViewport(id: string) {
  entries.delete(id);
  schedule();
}

/** The places as the core takes them; a hidden element (no box) has width and height 0. */
export function measure(list: ReadonlyMap<string, Entry>): ViewportRect[] {
  return [...list].map(([id, { element, doc }]) => {
    const r = element.getBoundingClientRect();
    const shown = element.isConnected && r.width > 0 && r.height > 0;
    return {
      id,
      doc,
      x: shown ? r.left : 0,
      y: shown ? r.top : 0,
      width: shown ? r.width : 0,
      height: shown ? r.height : 0,
    };
  });
}

function schedule() {
  if (frame === 0) frame = requestAnimationFrame(tick);
}

function tick() {
  frame = 0;
  if (client !== null) {
    const viewports = measure(entries);
    const dpr = window.devicePixelRatio;
    const text = JSON.stringify({ dpr, viewports });
    if (text !== sent) {
      sent = text;
      client.request({ type: "viewports", dpr, viewports }).catch(() => {
        // The core reports refused requests through the client's error listener.
        sent = "";
      });
    }
  }
  // Keep measuring while any viewport is mounted: layout changes move holes without events.
  if (entries.size > 0) schedule();
}
