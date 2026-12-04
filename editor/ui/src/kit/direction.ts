// Directions as people think of them: a heading and a height. Azimuth is the heading in
// degrees from −Z towards +X (the engine's convention: with north at −Z, 90 is east), and
// elevation the angle above the horizon (−90 straight down to 90 straight up), in D-016's
// right-handed, Y-up frame. The gizmo draws the direction from above: the horizon is its rim,
// and a point's distance from the centre is the cosine of its elevation.

export type Vec3 = [number, number, number];

const RADIANS = Math.PI / 180;

/** Rounded to 1e-4: what the gizmo and the angle fields write (tidy files, same direction). */
const tidy = (v: number) => Math.round(v * 1e4) / 1e4 + 0;

export function length(v: readonly number[]): number {
  return Math.hypot(v[0] ?? 0, v[1] ?? 0, v[2] ?? 0);
}

/** The heading and height of `v` in degrees (azimuth 0 when it points straight up or down). */
export function toAngles(v: readonly number[]): { azimuth: number; elevation: number } {
  const [x = 0, y = 0, z = 0] = v;
  const l = length(v);
  if (l === 0) return { azimuth: 0, elevation: 0 };
  const flat = Math.hypot(x, z);
  const azimuth = flat < 1e-9 ? 0 : Math.atan2(x, -z) / RADIANS;
  return { azimuth: tidy(azimuth) || 0, elevation: tidy(Math.asin(Math.max(-1, Math.min(1, y / l))) / RADIANS) };
}

/** The unit direction (times `scale`) of a heading and a height in degrees. */
export function fromAngles(azimuth: number, elevation: number, scale = 1): Vec3 {
  const a = azimuth * RADIANS;
  const e = Math.max(-90, Math.min(90, elevation)) * RADIANS;
  const flat = Math.cos(e) * scale;
  return [tidy(Math.sin(a) * flat), tidy(Math.sin(e) * scale), tidy(-Math.cos(a) * flat)];
}

/** Where `v` sits on the gizmo, in [-1, 1] (x right, y down the screen, as +X and +Z), and
 *  whether it points up (drawn filled) or down (drawn hollow). */
export function diskPoint(v: readonly number[]): { x: number; y: number; up: boolean } {
  const l = length(v) || 1;
  return { x: (v[0] ?? 0) / l, y: (v[2] ?? 0) / l, up: (v[1] ?? 0) >= 0 };
}

/** The unit direction at a gizmo point (clamped to the rim), on the side `up` says. */
export function fromDisk(x: number, y: number, up: boolean): Vec3 {
  const r = Math.hypot(x, y);
  const [dx, dz] = r > 1 ? [x / r, y / r] : [x, y];
  const height = Math.sqrt(Math.max(0, 1 - dx * dx - dz * dz));
  return [tidy(dx), tidy(up ? height : -height), tidy(dz)];
}
