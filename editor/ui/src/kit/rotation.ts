// Euler degrees and quaternions, in fe_math's order (`rotation_from_euler_degrees`): roll about
// Z first, then pitch about X, then yaw about Y (glam's EulerRot::YXZ; D-016 right-handed, Y
// up). The cooker owns the conversion of authored degrees (map placements); this mirror only
// shows an imported quaternion as degrees and turns a degree edit of one back into the
// quaternion the file stores, so what is stored is still exactly what cooks.

export type Quaternion = [number, number, number, number];
export type EulerDegrees = [number, number, number];

const RADIANS = Math.PI / 180;

function multiply(a: Quaternion, b: Quaternion): Quaternion {
  const [ax, ay, az, aw] = a;
  const [bx, by, bz, bw] = b;
  return [
    aw * bx + ax * bw + ay * bz - az * by,
    aw * by - ax * bz + ay * bw + az * bx,
    aw * bz + ax * by - ay * bx + az * bw,
    aw * bw - ax * bx - ay * by - az * bz,
  ];
}

/** `[x, y, z]` degrees as a unit quaternion `[x, y, z, w]`; whole turns give the same one. */
export function quaternionFromDegrees(degrees: readonly number[]): Quaternion {
  const half = degrees.map((d) => ((((d % 360) + 360) % 360) * RADIANS) / 2);
  const [x, y, z] = [half[0] ?? 0, half[1] ?? 0, half[2] ?? 0];
  const yaw: Quaternion = [0, Math.sin(y), 0, Math.cos(y)];
  const pitch: Quaternion = [Math.sin(x), 0, 0, Math.cos(x)];
  const roll: Quaternion = [0, 0, Math.sin(z), Math.cos(z)];
  return multiply(multiply(yaw, pitch), roll);
}

const round = (d: number) => Math.round(d * 1e4) / 1e4 + 0;

/** One `[x, y, z]` degrees of a quaternion (pitch in [-90, 90]), rounded to 1e-4 degrees. */
export function degreesFromQuaternion(q: readonly number[]): EulerDegrees {
  const length = Math.hypot(...q) || 1;
  const [x, y, z, w] = q.map((v) => v / length) as Quaternion;
  // Rotation matrix entries of Ry * Rx * Rz (row, column).
  const m12 = 2 * (y * z - w * x);
  const m02 = 2 * (x * z + w * y);
  const m22 = 1 - 2 * (x * x + y * y);
  const m10 = 2 * (x * y + w * z);
  const m11 = 1 - 2 * (x * x + z * z);
  const pitch = Math.asin(Math.max(-1, Math.min(1, -m12)));
  if (Math.abs(m12) > 1 - 1e-9) {
    // Gimbal lock: yaw and roll turn about the same axis; put it all in yaw.
    const m00 = 1 - 2 * (y * y + z * z);
    const m20 = 2 * (x * z - w * y);
    return [round(pitch / RADIANS), round(Math.atan2(-m20, m00) / RADIANS), 0];
  }
  return [round(pitch / RADIANS), round(Math.atan2(m02, m22) / RADIANS), round(Math.atan2(m10, m11) / RADIANS)];
}

/** The degrees to show for a stored quaternion: the ones typed when they still make it (1200
 *  stays 1200), else derived from it. */
export function shownDegrees(value: readonly number[], typed: readonly number[] | null): number[] {
  return typed !== null && sameRotation(quaternionFromDegrees(typed), value) ? [...typed] : degreesFromQuaternion(value);
}

/** Two quaternions are the same rotation (q and -q are). */
export function sameRotation(a: readonly number[], b: readonly number[], epsilon = 1e-6): boolean {
  const dot = a.reduce((sum, v, i) => sum + v * (b[i] ?? 0), 0);
  return Math.abs(Math.abs(dot) - 1) < epsilon;
}
