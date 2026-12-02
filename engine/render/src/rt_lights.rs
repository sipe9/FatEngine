//! Local lights for ray hits (M7.2, global-illumination.md): a world-space grid of the lights
//! whose range reaches each cell, made on the CPU each frame, so that hit shading and the
//! reference path tracer on the scene look at the lights near a hit instead of every light
//! (`RtHit.hlsli`'s `rt_light_range`).
//!
//! - The grid spans the bounds of the lights with a range (their spheres), at most
//!   [`GRID_REACH`] metres from the camera on each axis, in [`GRID`] cells.
//! - Lights without a range (they reach everywhere) are in one global list every point sees.
//! - Exact while every ranged light's sphere is inside the grid: no ranged light reaches a
//!   point outside it. When the camera clamp cuts lights off ([`LightGrid::clamped`]), points
//!   outside the grid see only the global lights in hit shading; the reference then looks at
//!   every light there.

use fe_math::Vec3;

use crate::types::GpuLight;

/// Cells across, down and deep (`RtHit.hlsli`'s `RT_LIGHT_GRID`).
pub const GRID: [u32; 3] = [16, 8, 16];
/// Cells in the grid.
pub const CELLS: usize = (GRID[0] * GRID[1] * GRID[2]) as usize;
/// The grid reaches at most this far from the camera on each axis (metres).
pub const GRID_REACH: f32 = 256.0;

/// A light grid as the shaders read it: `words` starts with an `(offset, count)` pair per cell
/// (x fastest, then y, then z; offsets from the start of `words`), then the global list
/// (`global` lights), then the cells' lists.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LightGrid {
    /// The grid's minimum corner and its cells' size per axis (zero: no ranged lights, no grid).
    pub origin: [f32; 3],
    pub cell: [f32; 3],
    pub global: u32,
    /// Some ranged light reaches past the grid.
    pub clamped: bool,
    pub words: Vec<u32>,
}

impl LightGrid {
    /// Whether the grid has cells (some light has a range).
    pub fn has_cells(&self) -> bool {
        self.cell.iter().all(|c| *c > 0.0)
    }

    /// The lights a point sees: the global ones, then its cell's (`None`: outside the grid).
    pub fn lights_at(&self, p: Vec3) -> Option<Vec<u32>> {
        let global = &self.words[2 * CELLS..2 * CELLS + self.global as usize];
        if !self.has_cells() {
            return Some(global.to_vec());
        }
        let cell = cell_of(self, p)?;
        let (offset, count) = (self.words[2 * cell], self.words[2 * cell + 1]);
        let mut out = global.to_vec();
        out.extend_from_slice(&self.words[offset as usize..(offset + count) as usize]);
        Some(out)
    }
}

fn cell_of(grid: &LightGrid, p: Vec3) -> Option<usize> {
    let mut index = [0u32; 3];
    for axis in 0..3 {
        let c = ((p[axis] - grid.origin[axis]) / grid.cell[axis]).floor();
        if !(0.0..GRID[axis] as f32).contains(&c) {
            return None;
        }
        index[axis] = c as u32;
    }
    Some(((index[2] * GRID[1] + index[1]) * GRID[0] + index[0]) as usize)
}

/// The light grid of `lights` for a camera at `camera`.
pub fn light_grid(lights: &[GpuLight], camera: Vec3) -> LightGrid {
    let ranged: Vec<(u32, Vec3, f32)> = lights
        .iter()
        .enumerate()
        .filter(|(_, l)| l.range > 0.0)
        .map(|(i, l)| (i as u32, Vec3::from(l.position), l.range))
        .collect();
    let global: Vec<u32> = lights
        .iter()
        .enumerate()
        .filter(|(_, l)| l.range <= 0.0)
        .map(|(i, _)| i as u32)
        .collect();
    let mut grid = LightGrid {
        global: global.len() as u32,
        ..LightGrid::default()
    };
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for &(_, p, r) in &ranged {
        lo = lo.min(p - r);
        hi = hi.max(p + r);
    }
    let reach = Vec3::splat(GRID_REACH);
    let (box_lo, box_hi) = (lo.max(camera - reach), hi.min(camera + reach));
    let cells = Vec3::new(GRID[0] as f32, GRID[1] as f32, GRID[2] as f32);
    let mut lists: Vec<Vec<u32>> = vec![Vec::new(); CELLS];
    if !ranged.is_empty() && box_lo.cmplt(box_hi).all() {
        grid.clamped = box_lo != lo || box_hi != hi;
        // A hair larger, so points on the bounds fall inside.
        let size = ((box_hi - box_lo) * 1.0001 / cells).max(Vec3::splat(1e-3));
        grid.origin = box_lo.to_array();
        grid.cell = size.to_array();
        for &(light, p, r) in &ranged {
            let first = ((p - r - box_lo) / size).floor().max(Vec3::ZERO);
            let last = ((p + r - box_lo) / size).floor().min(cells - 1.0);
            if first.cmpgt(last).any() {
                continue;
            }
            let (first, last) = (first.as_uvec3(), last.as_uvec3());
            for z in first.z..=last.z {
                for y in first.y..=last.y {
                    for x in first.x..=last.x {
                        // Only cells the sphere reaches.
                        let cell_lo = box_lo + Vec3::new(x as f32, y as f32, z as f32) * size;
                        let nearest = p.clamp(cell_lo, cell_lo + size);
                        if nearest.distance_squared(p) <= r * r {
                            lists[((z * GRID[1] + y) * GRID[0] + x) as usize].push(light);
                        }
                    }
                }
            }
        }
    } else if !ranged.is_empty() {
        // Every ranged light is out of the camera's reach.
        grid.clamped = true;
    }
    let mut words = vec![0u32; 2 * CELLS];
    words.extend_from_slice(&global);
    for (cell, list) in lists.iter().enumerate() {
        words[2 * cell] = words.len() as u32;
        words[2 * cell + 1] = list.len() as u32;
        words.extend_from_slice(list);
    }
    grid.words = words;
    grid
}

#[cfg(test)]
mod tests {
    use super::*;

    fn light(position: Vec3, range: f32) -> GpuLight {
        GpuLight {
            position: position.to_array(),
            range,
            intensity: [1.0; 3],
            kind: 0,
            direction: [0.0, -1.0, 0.0],
            spot_scale: 0.0,
            spot_offset: 1.0,
            shadow: u32::MAX,
            radius: 0.0,
            flags: 0,
        }
    }

    /// xorshift in [0, 1).
    fn random(state: &mut u64) -> f32 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        (*state >> 40) as f32 / (1u64 << 24) as f32
    }

    #[test]
    fn every_point_sees_every_light_that_reaches_it() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut lights: Vec<GpuLight> = (0..300)
            .map(|_| {
                let p = Vec3::new(
                    random(&mut state) * 60.0 - 30.0,
                    random(&mut state) * 10.0,
                    random(&mut state) * 80.0 - 40.0,
                );
                light(p, 0.5 + random(&mut state) * 6.0)
            })
            .collect();
        lights.push(light(Vec3::new(0.0, 20.0, 0.0), 0.0));
        let grid = light_grid(&lights, Vec3::ZERO);
        assert!(grid.has_cells() && !grid.clamped);
        assert_eq!(grid.global, 1);
        let mut seen = 0usize;
        let mut listed = 0usize;
        for _ in 0..20_000 {
            let p = Vec3::new(
                random(&mut state) * 80.0 - 40.0,
                random(&mut state) * 24.0 - 6.0,
                random(&mut state) * 100.0 - 50.0,
            );
            let reaching: Vec<u32> = (0..lights.len() as u32)
                .filter(|&i| {
                    let l = &lights[i as usize];
                    l.range <= 0.0 || Vec3::from(l.position).distance(p) <= l.range
                })
                .collect();
            match grid.lights_at(p) {
                Some(list) => {
                    for i in &reaching {
                        assert!(list.contains(i), "light {i} reaches {p} but is not listed");
                    }
                    seen += reaching.len();
                    listed += list.len();
                }
                // Outside the grid: only the unranged light reaches.
                None => assert_eq!(reaching, vec![300], "at {p}"),
            }
        }
        // The cells are tight enough to be worth it: few lights listed that do not reach.
        assert!(listed < seen * 6, "{listed} listed for {seen} reaching");
    }

    #[test]
    fn the_camera_bounds_the_grid() {
        let lights = vec![
            light(Vec3::new(1.0, 0.0, 0.0), 2.0),
            light(Vec3::new(5000.0, 0.0, 0.0), 2.0),
        ];
        let grid = light_grid(&lights, Vec3::ZERO);
        assert!(grid.clamped);
        assert!(grid.origin[0] >= -GRID_REACH && grid.origin[0] < 0.0);
        assert_eq!(grid.lights_at(Vec3::new(1.5, 0.0, 0.0)), Some(vec![0]));
        assert_eq!(grid.lights_at(Vec3::new(5000.0, 0.0, 0.0)), None);
        let none = light_grid(&[light(Vec3::ZERO, 0.0)], Vec3::ZERO);
        assert!(!none.has_cells() && !none.clamped);
        assert_eq!(none.lights_at(Vec3::new(1e6, 0.0, 0.0)), Some(vec![0]));
    }
}
