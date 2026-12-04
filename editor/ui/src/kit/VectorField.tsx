// Two to four numbers in a row with colour-capped axes (X red, Y green, Z blue, W grey). With
// `uniform`, a lock toggle makes an edit to one axis set them all (scale).

import { useState } from "react";
import type { EditPhase, OnVectorEdit } from "./edit.ts";
import { NumberField } from "./NumberField.tsx";
import type { NumberFormat } from "./numbers.ts";

export interface VectorFieldProps extends NumberFormat {
  value: readonly number[];
  onEdit: OnVectorEdit;
  /** Letters for the caps (default X Y Z W). */
  labels?: readonly string[];
  step?: number;
  unit?: string;
  /** Offer the uniform lock; `true` starts locked. */
  uniform?: boolean;
  readOnly?: boolean;
  /** `data-fe-id` prefix: each axis gets `${id}/${index}`. */
  id?: string;
  /** Per axis: the selection disagrees. */
  mixed?: readonly boolean[];
}

const LETTERS = ["X", "Y", "Z", "W"] as const;

export function VectorField(props: VectorFieldProps) {
  const { value, onEdit, labels = LETTERS, uniform, id, mixed, ...format } = props;
  const [locked, setLocked] = useState(uniform === true);
  const edit = (axis: number, v: number, phase: EditPhase) => {
    if (locked) onEdit(value.map(() => v), phase);
    else onEdit(value.map((old, i) => (i === axis ? v : old)), phase, axis);
  };
  return (
    <div className="fe-vector">
      {uniform !== undefined && (
        <button
          type="button"
          className={locked ? "fe-lock on" : "fe-lock"}
          aria-pressed={locked}
          title={locked ? "Uniform: editing one axis sets all of them" : "Lock the axes together"}
          onClick={() => setLocked((l) => !l)}
        >
          <LockGlyph locked={locked} />
        </button>
      )}
      {value.map((v, i) => (
        <NumberField
          key={i}
          {...format}
          value={v}
          axis={Math.min(i, 3) as 0 | 1 | 2 | 3}
          axisLabel={labels[i]}
          mixed={mixed?.[i]}
          id={id === undefined ? undefined : `${id}/${i}`}
          onEdit={(n, phase) => edit(i, n, phase)}
        />
      ))}
    </div>
  );
}

function LockGlyph({ locked }: { locked: boolean }) {
  return (
    <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
      <rect x="3" y="7" width="10" height="7" rx="1" fill="none" stroke="currentColor" strokeWidth="1.5" />
      <path
        d={locked ? "M5.5 7V5a2.5 2.5 0 0 1 5 0v2" : "M5.5 7V5a2.5 2.5 0 0 1 4.8-1"}
        fill="none"
        stroke="currentColor"
        strokeWidth="1.5"
      />
    </svg>
  );
}
