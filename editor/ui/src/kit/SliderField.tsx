// A number with a known range: a fill bar with the value over it. Drag to scrub (it stays in
// the range), click to type (arithmetic allowed), arrow keys step when it has focus. Used
// when a property's schema gives both a minimum and a maximum.

import { type KeyboardEvent, type PointerEvent, useRef, useState } from "react";
import { evalArithmetic } from "./arithmetic.ts";
import type { Mixed, OnEdit } from "./edit.ts";
import { clampNumber, formatNumber, stepFor, tidy } from "./numbers.ts";

export interface SliderFieldProps extends Mixed {
  value: number;
  min: number;
  max: number;
  onEdit: OnEdit<number>;
  integer?: boolean;
  decimals?: number;
  step?: number;
  unit?: string;
  readOnly?: boolean;
  id?: string;
  title?: string;
}

export function SliderField(props: SliderFieldProps) {
  const { value, min, max, onEdit, unit, readOnly, id, title, mixed } = props;
  const format = { min, max, integer: props.integer, decimals: props.decimals };
  const step = props.step ?? stepFor(format);
  const [typing, setTyping] = useState(false);
  const bar = useRef<HTMLDivElement>(null);
  const drag = useRef<{ pointer: number; startX: number; start: number; last: number; moved: boolean } | null>(null);

  const snap = (n: number) => clampNumber(tidy(Math.round(n / step) * step), format);
  const atX = (clientX: number) => {
    const r = bar.current?.getBoundingClientRect();
    if (r === undefined || r.width === 0) return value;
    return snap(min + ((clientX - r.left) / r.width) * (max - min));
  };

  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    if (readOnly || e.button !== 0) return;
    e.preventDefault();
    e.currentTarget.focus(); // for Escape (cancel) and the arrow keys
    e.currentTarget.setPointerCapture(e.pointerId);
    drag.current = { pointer: e.pointerId, startX: e.clientX, start: value, last: value, moved: false };
  };
  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (d === null || d.pointer !== e.pointerId) return;
    if (!d.moved && Math.abs(e.clientX - d.startX) < 3) return;
    d.moved = true;
    const next = atX(e.clientX);
    if (next !== d.last) {
      d.last = next;
      onEdit(next, "preview");
    }
  };
  const onPointerUp = (e: PointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    if (d === null || d.pointer !== e.pointerId) return;
    drag.current = null;
    if (!d.moved) setTyping(true);
    else if (d.last !== d.start) onEdit(d.last, "commit");
  };
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (readOnly) return;
    const d = drag.current;
    if (e.key === "Escape" && d !== null) {
      drag.current = null;
      if (d.moved && d.last !== d.start) onEdit(d.start, "cancel");
    } else if (e.key === "Enter") {
      setTyping(true);
    } else if (["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(e.key)) {
      e.preventDefault();
      const sign = e.key === "ArrowRight" || e.key === "ArrowUp" ? 1 : -1;
      const scale = e.shiftKey ? 0.1 : e.ctrlKey ? 10 : 1;
      const next = clampNumber(tidy(value + sign * step * scale), format);
      if (next !== value) onEdit(next, "commit");
    }
  };

  if (typing) {
    return (
      <div className="fe-number fe-slider-typing" title={title}>
        <input
          className="fe-number-input"
          autoFocus
          spellCheck={false}
          defaultValue={mixed ? "" : formatNumber(value, format)}
          data-fe-id={id}
          onFocus={(e) => e.currentTarget.select()}
          onKeyDown={(e) => {
            if (e.key === "Enter") e.currentTarget.blur();
            if (e.key === "Escape") setTyping(false);
          }}
          onBlur={(e) => {
            setTyping(false);
            const r = evalArithmetic(e.currentTarget.value, value);
            if (r !== null) {
              const next = clampNumber(r, format);
              if (next !== value || mixed) onEdit(next, "commit");
            }
          }}
        />
        {unit && <span className="fe-unit">{unit}</span>}
      </div>
    );
  }
  const fraction = max > min ? (clampNumber(value, format) - min) / (max - min) : 0;
  return (
    <div
      ref={bar}
      className={readOnly ? "fe-slider read-only" : "fe-slider"}
      role="slider"
      tabIndex={readOnly ? -1 : 0}
      aria-valuemin={min}
      aria-valuemax={max}
      aria-valuenow={value}
      aria-readonly={readOnly}
      title={title ?? "Drag to adjust, click to type"}
      data-fe-id={id}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={onPointerUp}
      onKeyDown={onKeyDown}
    >
      <div className="fe-slider-fill" style={{ width: `${mixed ? 0 : fraction * 100}%` }} />
      <span className="fe-slider-value">
        {mixed ? "Mixed" : formatNumber(value, format)}
        {unit && !mixed && <span className="fe-unit"> {unit}</span>}
      </span>
    </div>
  );
}
