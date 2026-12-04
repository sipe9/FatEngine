// A colour as numbers in [0, 1]: a swatch that opens the system colour picker, and a field
// per channel (R G B, and A when there are four). The picker previews while it is open and
// commits when it closes. Values are shown as stored: no transfer function is applied.

import { useEffect, useRef } from "react";
import type { OnVectorEdit } from "./edit.ts";
import { VectorField } from "./VectorField.tsx";

export interface ColorFieldProps {
  value: readonly number[];
  onEdit: OnVectorEdit;
  readOnly?: boolean;
  /** `data-fe-id` prefix: the swatch is `${id}/swatch`, each channel `${id}/${index}`. */
  id?: string;
  /** Channel range (default 0 to 1). */
  max?: number;
  /** Per channel: the selection disagrees (the swatch then shows no one colour). */
  mixed?: readonly boolean[];
}

const CHANNELS = ["R", "G", "B", "A"] as const;

function hexOf(value: readonly number[], max: number): string {
  return `#${[0, 1, 2]
    .map((i) => {
      const byte = Math.round(Math.min(1, Math.max(0, (value[i] ?? 0) / max)) * 255);
      return byte.toString(16).padStart(2, "0");
    })
    .join("")}`;
}

function channelsOf(hex: string, value: readonly number[], max: number): number[] {
  const rgb = [1, 3, 5].map((at) => (Number.parseInt(hex.slice(at, at + 2), 16) / 255) * max);
  return value.map((old, i) => (i < 3 ? Number((rgb[i] ?? 0).toFixed(4)) : old));
}

export function ColorField({ value, onEdit, readOnly, id, max = 1, mixed }: ColorFieldProps) {
  const picker = useRef<HTMLInputElement>(null);
  const latest = useRef({ value, onEdit, previewed: false });
  latest.current.value = value;
  latest.current.onEdit = onEdit;

  // React's onChange is the input event (the picker moving); `change` fires when it closes.
  useEffect(() => {
    const el = picker.current;
    if (el === null) return;
    const close = () => {
      const l = latest.current;
      l.onEdit(channelsOf(el.value, l.value, max), "commit");
      l.previewed = false;
    };
    el.addEventListener("change", close);
    return () => el.removeEventListener("change", close);
  }, [max]);

  const hex = hexOf(value, max);
  const differ = mixed?.slice(0, 3).some((m) => m) === true;
  return (
    <div className="fe-color">
      <label
        className={differ ? "fe-swatch mixed" : "fe-swatch"}
        style={differ ? undefined : { background: hex }}
        title={differ ? "Mixed: click to pick one colour for all" : readOnly ? hex : `${hex}: click to pick`}
      >
        <input
          ref={picker}
          type="color"
          value={hex}
          disabled={readOnly}
          data-fe-id={id === undefined ? undefined : `${id}/swatch`}
          onChange={(e) => {
            latest.current.previewed = true;
            onEdit(channelsOf(e.target.value, value, max), "preview");
          }}
        />
      </label>
      <VectorField
        value={value}
        labels={CHANNELS}
        min={0}
        max={max}
        decimals={3}
        step={max / 200}
        readOnly={readOnly}
        id={id}
        mixed={mixed}
        onEdit={onEdit}
      />
    </div>
  );
}
