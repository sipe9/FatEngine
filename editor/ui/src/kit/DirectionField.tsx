// A direction: X Y Z, a gizmo that shows it from above and sets it by dragging, and its
// azimuth and elevation in degrees. Dragging the gizmo previews and commits on release
// (Escape puts the direction back); it keeps the side of the horizon the direction is on.
// Angle edits keep the vector's length; gizmo drags write a unit vector.

import { type PointerEvent, useRef } from "react";
import { diskPoint, fromAngles, fromDisk, length, toAngles } from "./direction.ts";
import type { EditPhase, OnVectorEdit } from "./edit.ts";
import { NumberField } from "./NumberField.tsx";
import { VectorField } from "./VectorField.tsx";

export interface DirectionFieldProps {
  value: readonly number[];
  onEdit: OnVectorEdit;
  readOnly?: boolean;
  /** `data-fe-id` prefix: the axes get `${id}/0..2`, the gizmo `${id}:gizmo`, the angles
   *  `${id}:azimuth` and `${id}:elevation`. */
  id?: string;
  /** Per axis: the selection disagrees. The angles then show as mixed and the gizmo has no
   *  dot; an angle or a drag sets the whole direction. */
  mixed?: readonly boolean[];
}

/** The gizmo's size in CSS pixels, and its radius for the horizon. */
const SIZE = 56;
const RADIUS = 24;

interface Drag {
  pointer: number;
  start: number[];
  up: boolean;
  onEscape: (e: KeyboardEvent) => void;
}

export function DirectionField({ value, onEdit, readOnly, id, mixed }: DirectionFieldProps) {
  const drag = useRef<Drag | null>(null);
  const { azimuth, elevation } = toAngles(value);
  const point = diskPoint(value);
  const scale = length(value) || 1;
  const differ = mixed?.some((m) => m) === true;
  const sub = (part: string) => (id === undefined ? undefined : `${id}:${part}`);

  const at = (e: PointerEvent<SVGSVGElement>) => {
    const box = e.currentTarget.getBoundingClientRect();
    const x = ((e.clientX - box.left) / box.width) * SIZE - SIZE / 2;
    const y = ((e.clientY - box.top) / box.height) * SIZE - SIZE / 2;
    return [x / RADIUS, y / RADIUS] as const;
  };
  const end = (phase: EditPhase) => {
    const d = drag.current;
    if (d === null) return;
    window.removeEventListener("keydown", d.onEscape, true);
    drag.current = null;
    // The pointer down already previewed, so there is always something to cancel.
    if (phase === "cancel") onEdit([...d.start], "cancel");
  };
  const onPointerDown = (e: PointerEvent<SVGSVGElement>) => {
    if (readOnly || e.button !== 0) return;
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    const onEscape = (k: KeyboardEvent) => {
      if (k.key !== "Escape") return;
      k.preventDefault();
      k.stopPropagation();
      end("cancel");
    };
    window.addEventListener("keydown", onEscape, true);
    drag.current = { pointer: e.pointerId, start: [...value], up: point.up, onEscape };
    const [x, y] = at(e);
    onEdit(fromDisk(x, y, point.up), "preview");
  };
  const onPointerMove = (e: PointerEvent<SVGSVGElement>) => {
    const d = drag.current;
    if (d === null || d.pointer !== e.pointerId) return;
    const [x, y] = at(e);
    onEdit(fromDisk(x, y, d.up), "preview");
  };
  const onPointerUp = (e: PointerEvent<SVGSVGElement>) => {
    const d = drag.current;
    if (d === null || d.pointer !== e.pointerId) return;
    const [x, y] = at(e);
    end("commit");
    onEdit(fromDisk(x, y, d.up), "commit");
  };

  const dot = { x: SIZE / 2 + point.x * RADIUS, y: SIZE / 2 + point.y * RADIUS };
  return (
    <div className="fe-direction">
      <VectorField value={value} decimals={3} readOnly={readOnly} id={id} mixed={mixed} onEdit={onEdit} />
      <div className="fe-direction-row">
        <svg
          className={readOnly ? "fe-direction-gizmo read-only" : "fe-direction-gizmo"}
          viewBox={`0 0 ${SIZE} ${SIZE}`}
          width={SIZE}
          height={SIZE}
          role="img"
          aria-label={differ ? "Mixed directions" : `Azimuth ${azimuth} degrees, elevation ${elevation} degrees`}
          data-fe-id={sub("gizmo")}
          onPointerDown={onPointerDown}
          onPointerMove={onPointerMove}
          onPointerUp={onPointerUp}
          onLostPointerCapture={() => end("cancel")}
        >
          <title>Drag to aim (seen from above: −Z up, +X right)</title>
          <circle className="fe-direction-horizon" cx={SIZE / 2} cy={SIZE / 2} r={RADIUS} />
          <circle className="fe-direction-ring" cx={SIZE / 2} cy={SIZE / 2} r={RADIUS * Math.cos(30 * (Math.PI / 180))} />
          <circle className="fe-direction-ring" cx={SIZE / 2} cy={SIZE / 2} r={RADIUS * Math.cos(60 * (Math.PI / 180))} />
          <path className="fe-direction-axes" d={`M${SIZE / 2} ${SIZE / 2 - RADIUS}V${SIZE / 2 + RADIUS}M${SIZE / 2 - RADIUS} ${SIZE / 2}H${SIZE / 2 + RADIUS}`} />
          <path className="fe-direction-north" d={`M${SIZE / 2} ${SIZE / 2 - RADIUS - 1}l-3 -3h6z`} />
          {!differ && (
            <>
              <line className="fe-direction-arm" x1={SIZE / 2} y1={SIZE / 2} x2={dot.x} y2={dot.y} />
              <circle className={point.up ? "fe-direction-dot up" : "fe-direction-dot"} cx={dot.x} cy={dot.y} r={3.5} />
            </>
          )}
        </svg>
        <div className="fe-direction-angles">
          <NumberField
            value={azimuth}
            unit="° az"
            decimals={2}
            readOnly={readOnly}
            mixed={differ}
            id={sub("azimuth")}
            title="Azimuth: the heading from −Z towards +X"
            onEdit={(a, phase) => onEdit(fromAngles(a, elevation, scale), phase)}
          />
          <NumberField
            value={elevation}
            unit="° el"
            decimals={2}
            min={-90}
            max={90}
            readOnly={readOnly}
            mixed={differ}
            id={sub("elevation")}
            title="Elevation: the angle above the horizon"
            onEdit={(el, phase) => onEdit(fromAngles(azimuth, el, scale), phase)}
          />
        </div>
      </div>
    </div>
  );
}
