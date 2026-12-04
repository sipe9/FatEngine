import assert from "node:assert/strict";
import { test } from "node:test";
import { degreesFromQuaternion, quaternionFromDegrees, sameRotation, shownDegrees } from "./rotation.ts";

const close = (a: readonly number[], b: readonly number[]) =>
  a.every((v, i) => Math.abs(v - (b[i] ?? NaN)) < 1e-6) || assert.fail(`${a} != ${b}`);

/** v rotated by q. */
function rotate(q: readonly number[], v: [number, number, number]): number[] {
  const [x, y, z, w] = q as [number, number, number, number];
  const [vx, vy, vz] = v;
  // t = 2 (q.xyz × v); v' = v + w t + q.xyz × t
  const tx = 2 * (y * vz - z * vy);
  const ty = 2 * (z * vx - x * vz);
  const tz = 2 * (x * vy - y * vx);
  return [vx + w * tx + (y * tz - z * ty), vy + w * ty + (z * tx - x * tz), vz + w * tz + (x * ty - y * tx)];
}

test("degrees rotate in fe_math's order: roll, then pitch, then yaw", () => {
  close(rotate(quaternionFromDegrees([0, 90, 0]), [0, 0, -1]), [-1, 0, 0]);
  close(rotate(quaternionFromDegrees([90, 0, 0]), [0, 0, -1]), [0, 1, 0]);
  close(rotate(quaternionFromDegrees([0, 0, 90]), [1, 0, 0]), [0, 1, 0]);
  // Yaw outermost: roll +X to +Y, then yaw 90 leaves +Y alone.
  close(rotate(quaternionFromDegrees([0, 90, 90]), [1, 0, 0]), [0, 1, 0]);
  // The same quaternion fe_math gives for [10, 20, 30] (glam DQuat::from_euler(YXZ)).
  close(quaternionFromDegrees([10, 20, 30]), [0.12767944, 0.14487813, 0.23929834, 0.95154852]);
});

test("whole turns give the same quaternion", () => {
  close(quaternionFromDegrees([0, 1200, 0]), quaternionFromDegrees([0, 120, 0]));
  close(quaternionFromDegrees([360, -720, 0]), [0, 0, 0, 1]);
});

test("degrees of a quaternion give it back", () => {
  for (const d of [
    [0, 0, 0],
    [10, 20, 30],
    [-45, 170, -120],
    [89, -30, 5],
    [90, 40, 0],
  ]) {
    const q = quaternionFromDegrees(d);
    assert.ok(sameRotation(quaternionFromDegrees(degreesFromQuaternion(q)), q), `${d}`);
  }
  assert.deepEqual(degreesFromQuaternion([0, 0, 0, 1]), [0, 0, 0]);
  assert.deepEqual(degreesFromQuaternion(quaternionFromDegrees([10, 20, 30])), [10, 20, 30]);
});

test("typed degrees are kept while the quaternion is still theirs", () => {
  const typed = [0, 1200, 0];
  const q = quaternionFromDegrees(typed);
  assert.deepEqual(shownDegrees(q, typed), typed);
  assert.deepEqual(shownDegrees(q.map((v) => -v), typed), typed, "q and -q are one rotation");
  // Changed elsewhere (undo, another editor): derived again.
  assert.deepEqual(shownDegrees([0, 0, 0, 1], typed), [0, 0, 0]);
  assert.deepEqual(shownDegrees(q, null), [0, 120, 0]);
});
