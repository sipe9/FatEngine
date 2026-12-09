// Where an element is drawn, for the host's viewport places (`viewports.ts`). Plain types, so
// Node tests can run it without a DOM.

/** A box as `getBoundingClientRect` gives it. */
export interface Box {
  left: number;
  top: number;
  width: number;
  height: number;
}

/** What placing needs of an element. */
export interface Placeable {
  readonly isConnected: boolean;
  getBoundingClientRect(): Box;
  checkVisibility?(options?: { visibilityProperty?: boolean }): boolean;
}

/** Whether `e` is drawn: `visibility: hidden` keeps its box, so the box alone cannot tell. */
export function visible(e: Pick<Placeable, "checkVisibility">): boolean {
  return typeof e.checkVisibility !== "function" || e.checkVisibility({ visibilityProperty: true });
}

/** `e`'s box if it is drawn and not empty, else none. */
export function drawnBox(e: Placeable): Box | null {
  if (!e.isConnected || !visible(e)) return null;
  const r = e.getBoundingClientRect();
  return r.width > 0 && r.height > 0 ? { left: r.left, top: r.top, width: r.width, height: r.height } : null;
}
