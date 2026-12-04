import assert from "node:assert/strict";
import { test } from "node:test";
import { diskPoint, fromAngles, fromDisk, toAngles } from "./direction.ts";

const close = (a: readonly number[], b: readonly number[], eps = 1e-4) =>
  a.every((v, i) => Math.abs(v - (b[i] ?? NaN)) <= eps) || assert.fail(`${a} != ${b}`);

test("azimuth turns from -Z towards +X, elevation rises from the horizon", () => {
  assert.deepEqual(toAngles([0, 0, -1]), { azimuth: 0, elevation: 0 });
  assert.deepEqual(toAngles([1, 0, 0]), { azimuth: 90, elevation: 0 });
  assert.deepEqual(toAngles([0, 0, 1]), { azimuth: 180, elevation: 0 });
  assert.deepEqual(toAngles([-1, 0, 0]), { azimuth: -90, elevation: 0 });
  assert.deepEqual(toAngles([0, 5, 0]), { azimuth: 0, elevation: 90 });
  assert.deepEqual(toAngles([0, -1, 0]), { azimuth: 0, elevation: -90 });
  // Length does not matter (a sun direction may be any length but zero).
  assert.deepEqual(toAngles([2, 2, 0]), { azimuth: 90, elevation: 45 });
});

test("angles give the direction back, at the length asked", () => {
  close(fromAngles(90, 0), [1, 0, 0]);
  close(fromAngles(0, 45, 2), [0, Math.SQRT2, -Math.SQRT2]);
  for (const v of [
    [0.3, 0.8, -0.52],
    [-0.6, -0.7, 0.39],
    [0.1, 0.2, 0.97],
  ]) {
    const { azimuth, elevation } = toAngles(v);
    const l = Math.hypot(...v);
    close(fromAngles(azimuth, elevation, l), v, 1e-3);
  }
  close(fromAngles(30, 120), [0, 1, 0], 1e-4);
});

test("the gizmo shows a direction from above and sets it on the same side of the horizon", () => {
  assert.deepEqual(diskPoint([0, 1, 0]), { x: 0, y: 0, up: true });
  assert.deepEqual(diskPoint([2, 0, 0]), { x: 1, y: 0, up: true });
  assert.deepEqual(diskPoint([0, -0.5, 0]), { x: 0, y: 0, up: false });
  close(fromDisk(0, 0, true), [0, 1, 0]);
  close(fromDisk(0, 0, false), [0, -1, 0]);
  close(fromDisk(0.6, 0, false), [0.6, -0.8, 0]);
  // Outside the rim: on the horizon, in that heading.
  close(fromDisk(0, -3, true), [0, 0, -1]);
  // A point and its direction agree.
  const v = fromDisk(-0.3, 0.4, true);
  const p = diskPoint(v);
  close([p.x, p.y], [-0.3, 0.4]);
});
