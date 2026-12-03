// Number display and clamping shared by the numeric controls.

export interface NumberFormat {
  /** Whole numbers only. */
  integer?: boolean;
  /** Most decimals shown (default 3); trailing zeros are dropped. */
  decimals?: number;
  min?: number;
  max?: number;
}

/** The value as a field shows it: rounded to `decimals`, trailing zeros dropped, and a float
 *  keeps one decimal ("5.0") so it reads as a float. */
export function formatNumber(value: number, format: NumberFormat = {}): string {
  if (!Number.isFinite(value)) return String(value);
  if (format.integer) return String(Math.round(value));
  const text = String(Number(value.toFixed(format.decimals ?? 3)));
  return text.includes(".") || text.includes("e") ? text : `${text}.0`;
}

/** Within [min, max], and whole when the format says so. */
export function clampNumber(value: number, format: NumberFormat = {}): number {
  let v = format.integer ? Math.round(value) : value;
  if (format.min !== undefined) v = Math.max(format.min, v);
  if (format.max !== undefined) v = Math.min(format.max, v);
  return v;
}

/** A drag step that suits the range: about 200 steps across it, or `fallback`. */
export function stepFor(format: NumberFormat, fallback = 0.1): number {
  if (format.integer) return 1;
  if (format.min !== undefined && format.max !== undefined && format.max > format.min) {
    const raw = (format.max - format.min) / 200;
    return 10 ** Math.floor(Math.log10(raw));
  }
  return fallback;
}

/** Drops float noise from a dragged value (0.30000000000000004 → 0.3). */
export function tidy(value: number): number {
  return Number.parseFloat(value.toFixed(6));
}
