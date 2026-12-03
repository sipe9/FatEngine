// A number: drag sideways to scrub, click to type. Typing accepts arithmetic ("5+5", "*2")
// and commits on Enter or when focus leaves; Escape drops it. While scrubbing, Shift is
// fine (a tenth of a step) and Ctrl coarse (ten steps); Escape puts the value back.

import { type KeyboardEvent, type PointerEvent, useRef, useState } from "react";
import { evalArithmetic } from "./arithmetic.ts";
import type { Mixed, OnEdit } from "./edit.ts";
import { clampNumber, formatNumber, type NumberFormat, stepFor, tidy } from "./numbers.ts";

export interface NumberFieldProps extends NumberFormat, Mixed {
  value: number;
  onEdit: OnEdit<number>;
  /** Value per 4 px of drag (default: from the range, or 0.1). */
  step?: number;
  /** Shown after the value ("m", "lux"). */
  unit?: string;
  /** Colour cap on the left: an axis or channel index (0 = X/R ... 3 = W/A). */
  axis?: 0 | 1 | 2 | 3;
  /** A letter in the cap ("X", "R"). */
  axisLabel?: string;
  readOnly?: boolean;
  id?: string;
  title?: string;
}

/** Pixels of drag per step. */
const PX_PER_STEP = 4;
/** Movement before a press counts as a drag. */
const DRAG_THRESHOLD = 3;

interface Drag {
  pointer: number;
  startX: number;
  start: number;
  last: number;
  moved: boolean;
  /** Escape while dragging (the field has no focus, so the window listens). */
  onEscape: (e: globalThis.KeyboardEvent) => void;
}

export function NumberField(props: NumberFieldProps) {
  const { value, onEdit, unit, axis, axisLabel, readOnly, id, title, mixed } = props;
  const format: NumberFormat = props;
  const [draft, setDraft] = useState<string | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const drag = useRef<Drag | null>(null);
  const cancelled = useRef(false);
  const step = props.step ?? stepFor(format);

  const commitDraft = () => {
    const text = draft;
    setDraft(null);
    if (cancelled.current || text === null) {
      cancelled.current = false;
      return;
    }
    const result = evalArithmetic(text, value);
    if (result === null) return;
    const next = clampNumber(result, format);
    if (next !== value || mixed) onEdit(next, "commit");
  };

  const onPointerDown = (e: PointerEvent<HTMLInputElement>) => {
    if (readOnly || e.button !== 0 || document.activeElement === e.currentTarget) return;
    e.preventDefault(); // a drag scrubs; only a click focuses the field
    e.currentTarget.setPointerCapture(e.pointerId);
    const onEscape = (ev: globalThis.KeyboardEvent) => {
      const d = drag.current;
      if (ev.key !== "Escape" || d === null) return;
      endDrag(d);
      if (d.moved && d.last !== d.start) onEdit(d.start, "cancel");
    };
    window.addEventListener("keydown", onEscape);
    drag.current = { pointer: e.pointerId, startX: e.clientX, start: value, last: value, moved: false, onEscape };
  };
  const endDrag = (d: Drag) => {
    window.removeEventListener("keydown", d.onEscape);
    drag.current = null;
  };
  const onPointerMove = (e: PointerEvent<HTMLInputElement>) => {
    const d = drag.current;
    if (d === null || d.pointer !== e.pointerId) return;
    const dx = e.clientX - d.startX;
    if (!d.moved && Math.abs(dx) <= DRAG_THRESHOLD) return;
    d.moved = true;
    const scale = e.shiftKey ? 0.1 : e.ctrlKey ? 10 : 1;
    const next = clampNumber(tidy(d.start + Math.round(dx / PX_PER_STEP) * step * scale), format);
    if (next !== d.last) {
      d.last = next;
      onEdit(next, "preview");
    }
  };
  const onPointerUp = (e: PointerEvent<HTMLInputElement>) => {
    const d = drag.current;
    if (d === null || d.pointer !== e.pointerId) return;
    endDrag(d);
    if (d.moved) {
      if (d.last !== d.start) onEdit(d.last, "commit");
    } else {
      input.current?.focus();
      input.current?.select();
    }
  };
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") {
      e.currentTarget.blur();
    } else if (e.key === "Escape") {
      cancelled.current = true;
      e.currentTarget.blur();
    } else if ((e.key === "ArrowUp" || e.key === "ArrowDown") && draft === null && !readOnly) {
      e.preventDefault();
      const scale = e.shiftKey ? 0.1 : e.ctrlKey ? 10 : 1;
      const sign = e.key === "ArrowUp" ? 1 : -1;
      onEdit(clampNumber(tidy(value + sign * step * scale), format), "commit");
    }
  };

  const shown = draft ?? (mixed ? "" : formatNumber(value, format));
  return (
    <div className={axis === undefined ? "fe-number" : `fe-number fe-axis-${axis}`} title={title}>
      {axisLabel && <span className="fe-axis-label">{axisLabel}</span>}
      <input
        ref={input}
        type="text"
        inputMode="decimal"
        spellCheck={false}
        className="fe-number-input"
        value={shown}
        readOnly={readOnly}
        placeholder={mixed ? "Mixed" : undefined}
        aria-invalid={draft !== null && draft.trim() !== "" && evalArithmetic(draft, value) === null}
        data-fe-id={id}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={onKeyDown}
        onBlur={commitDraft}
      />
      {unit && <span className="fe-unit">{unit}</span>}
    </div>
  );
}
