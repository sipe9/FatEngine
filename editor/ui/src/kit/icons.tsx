// The kit's glyphs: drawn on a 16 px grid with 1.5 px strokes in the text colour, so they sit
// with Atkinson Hyperlegible at 12 px.

export type Glyph = "add" | "open" | "refresh" | "remove" | "reset" | "grid" | "list" | "stats" | "realtime";

const PATHS: Record<Glyph, string> = {
  add: "M8 3.5v9M3.5 8h9",
  open: "M7 3.5H3.5v9h9V9M9.5 3.5h3v3M12.5 3.5 7.5 8.5",
  refresh: "M12.5 8a4.5 4.5 0 1 1-1.4-3.3M13 2.5v3h-3",
  remove: "M4 4l8 8M12 4l-8 8",
  reset: "M3.5 8a4.5 4.5 0 1 0 1.4-3.3M3 2.5v3h3",
  grid: "M3 3h4v4H3zM9 3h4v4H9zM3 9h4v4H3zM9 9h4v4H9z",
  list: "M3 4h10M3 8h10M3 12h10",
  stats: "M3 13h10M4.5 13V9M8 13V4M11.5 13V7",
  realtime: "M8 2.5a5.5 5.5 0 1 0 0 11 5.5 5.5 0 1 0 0-11M8 5v3l2 1.5",
};

export function Icon({ glyph, size = 13 }: { glyph: Glyph; size?: number }) {
  return (
    <svg viewBox="0 0 16 16" width={size} height={size} aria-hidden="true">
      <path d={PATHS[glyph]} fill="none" stroke="currentColor" strokeWidth="1.5" />
    </svg>
  );
}
