// The kit's glyphs: drawn on a 16 px grid with 1.5 px strokes in the text colour, so they sit
// with Atkinson Hyperlegible at 12 px.

export type Glyph =
  | "add"
  | "open"
  | "refresh"
  | "remove"
  | "reset"
  | "grid"
  | "list"
  | "stats"
  | "realtime"
  | "select"
  | "move"
  | "rotate"
  | "scale"
  | "angle"
  | "game"
  | "fullscreen"
  | "up"
  | "down";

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
  select: "M4.5 2.5v10l2.8-2.6 1.9 4.1 1.6-.7-1.9-4h3.6z",
  move: "M8 2v12M2 8h12M6 4l2-2 2 2M6 12l2 2 2-2M4 6 2 8l2 2M12 6l2 2-2 2",
  rotate: "M3.5 8a4.5 4.5 0 0 1 8.1-2.7M12 2.5v3H9M12.5 8a4.5 4.5 0 0 1-8.1 2.7M4 13.5v-3h3",
  scale: "M2.5 7.5h6v6h-6zM8.5 7.5l5-5M10 2.5h3.5V6",
  angle: "M2.5 13.5h11M2.5 13.5l8-9M8.5 13.5a6 6 0 0 0-1.8-4.3",
  game: "M5 5h6a3.5 3.5 0 0 1 3 5.3l-.8 1.5a1.5 1.5 0 0 1-2.5.2L9.5 10.5h-3L5.3 12a1.5 1.5 0 0 1-2.5-.2L2 10.3A3.5 3.5 0 0 1 5 5zM5.5 7v2.5M4.25 8.25h2.5M10.5 7.5h1M11 8.5v0",
  fullscreen: "M2.5 6V2.5H6M10 2.5h3.5V6M13.5 10v3.5H10M6 13.5H2.5V10",
  up: "M8 12.5v-9M4.5 7 8 3.5 11.5 7",
  down: "M8 3.5v9M4.5 9 8 12.5 11.5 9",
};

export function Icon({ glyph, size = 13 }: { glyph: Glyph; size?: number }) {
  return (
    <svg viewBox="0 0 16 16" width={size} height={size} aria-hidden="true">
      <path d={PATHS[glyph]} fill="none" stroke="currentColor" strokeWidth="1.5" />
    </svg>
  );
}
