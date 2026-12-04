// A rotation stored as a quaternion `[x, y, z, w]`, shown and edited as X Y Z degrees. The
// degrees typed are kept for as long as the stored quaternion is still the one they made, so
// typing 1200 shows 1200 (not 120) and the next edit of another axis starts from it.

import { useState } from "react";
import type { OnEdit } from "./edit.ts";
import { quaternionFromDegrees, shownDegrees } from "./rotation.ts";
import { VectorField } from "./VectorField.tsx";

export interface RotationFieldProps {
  /** The stored quaternion `[x, y, z, w]`. */
  value: readonly number[];
  onEdit: OnEdit<number[]>;
  readOnly?: boolean;
  /** `data-fe-id` prefix: each axis gets `${id}/${index}`. */
  id?: string;
}

export function RotationField({ value, onEdit, readOnly, id }: RotationFieldProps) {
  const [typed, setTyped] = useState<number[] | null>(null);
  const degrees = shownDegrees(value, typed);
  return (
    <VectorField
      value={degrees}
      unit="°"
      decimals={2}
      readOnly={readOnly}
      id={id}
      onEdit={(next, phase) => {
        setTyped(phase === "cancel" ? null : next);
        onEdit(quaternionFromDegrees(next), phase);
      }}
    />
  );
}
