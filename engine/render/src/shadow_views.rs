//! Local light shadow priorities (M6.11): which shadowed lights get the frame's
//! [`MAX_SHADOW_VIEWS`] shadow views, and at which view indices.
//!
//! - **Priority:** a light whose range does not reach the view casts no visible shadow and gets
//!   none. Others rank by how much of the screen their range covers (from their distance to the
//!   camera), weighted by the square root of their power, so a bright light counts a little
//!   more than a dim one of the same size ([`priority`]).
//! - **Hysteresis:** a light that holds views ranks [`HOLD_BOOST`] times higher, so two lights
//!   of about the same priority do not trade views as the camera moves. A light that drops out
//!   keeps its views for [`HOLD_FRAMES`] frames while no higher light needs them.
//! - **Stable indices:** a light keeps its view indices while it holds views, so its cached
//!   pages survive other lights coming and going; a new light takes the first free run of
//!   indices (six in a row for a point light). Only when the free indices are too scattered
//!   for it are the held lights packed again (those that move lose their pages). Free indices
//!   below the last used one hold [`unused_view`], which forgets its pages every frame.

use std::collections::BTreeMap;

use fe_math::{Frustum, Sphere, Vec3};

use crate::lighting::{LightShape, LocalLight};
use crate::types::{GpuShadowView, MAX_SHADOW_VIEWS, NO_SHADOW, SHADOW_VIEW_RESET};

/// A light that holds views ranks this much higher than it would otherwise.
pub const HOLD_BOOST: f32 = 1.5;
/// Frames a light keeps its views after it drops out of the selection, while they are free.
pub const HOLD_FRAMES: u64 = 30;
/// Within this fraction of its range from the camera a light counts as filling the screen.
const NEAR_FRACTION: f32 = 0.25;
/// A light with an unlimited range counts as reaching where its illuminance falls to this many
/// lux.
const UNLIMITED_LUX: f32 = 0.1;

/// The shadow views a light takes: one for a spot light, six for a point light.
pub fn view_count(light: &LocalLight) -> u32 {
    match light.shape {
        LightShape::Spot { .. } => 1,
        LightShape::Point => 6,
    }
}

/// How much a shadowed light's shadows matter from `camera`: 0 when its range does not reach
/// the `frustum`, else the screen its range covers, `(range / distance)²` up to
/// `1 / NEAR_FRACTION²` near the light, times the square root of its lumens.
pub fn priority(light: &LocalLight, camera: Vec3, frustum: &Frustum) -> f32 {
    let lumens = light.lumens.max(0.0);
    if lumens <= 0.0 {
        return 0.0;
    }
    let range = if light.range > 0.0 {
        light.range
    } else {
        (light.intensity() / UNLIMITED_LUX).sqrt()
    };
    if !frustum.intersects_sphere(&Sphere::new(light.position, range)) {
        return 0.0;
    }
    let distance = light.position.distance(camera).max(range * NEAR_FRACTION);
    (range / distance).powi(2) * lumens.sqrt()
}

/// A view index no light uses this frame: it forgets its pages every frame, and its near plane
/// lies beyond everything, so no marking, invalidation or culling test ever touches it.
pub fn unused_view() -> GpuShadowView {
    GpuShadowView {
        view_projection: [[0.0; 4]; 4],
        position: [0.0, 0.0, 0.0, 1e30],
        forward: [0.0, 0.0, 1.0, 1.0],
        range: 0.0,
        flags: SHADOW_VIEW_RESET,
        reserved: [0; 2],
    }
}

/// A light that holds views.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Held {
    first: u32,
    count: u32,
    /// The last frame it was selected (not only held over).
    selected: u64,
}

/// This frame's views.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Assignment {
    /// Per light (as given): its first view index, or [`NO_SHADOW`].
    pub first: Vec<u32>,
    /// The views, indexed as `first` says; unused indices hold [`unused_view`].
    pub views: Vec<GpuShadowView>,
}

/// Which lights hold which views, kept across frames. Lights are known by their index in the
/// scene's light list.
#[derive(Debug, Default)]
pub struct ShadowViews {
    held: BTreeMap<usize, Held>,
    frame: u64,
}

impl ShadowViews {
    pub fn new() -> ShadowViews {
        ShadowViews::default()
    }

    /// Forget every light's views (shadows off this frame).
    pub fn clear(&mut self) {
        self.held.clear();
    }

    /// The lights that hold views and their first view index, by light index.
    pub fn holders(&self) -> impl Iterator<Item = (usize, u32)> + '_ {
        self.held.iter().map(|(&i, h)| (i, h.first))
    }

    /// Assign this frame's views to `lights` seen from `camera` through `frustum`.
    pub fn assign(&mut self, lights: &[LocalLight], camera: Vec3, frustum: &Frustum) -> Assignment {
        self.frame += 1;
        let frame = self.frame;
        let capacity = MAX_SHADOW_VIEWS;
        // Lights that are gone, no longer shadowed or changed shape give their views back.
        self.held.retain(|&i, h| {
            lights
                .get(i)
                .is_some_and(|l| l.shadows && view_count(l) == h.count)
        });
        // Rank the shadowed lights that reach the view.
        let mut ranked: Vec<(f32, usize)> = lights
            .iter()
            .enumerate()
            .filter(|(_, l)| l.shadows)
            .filter_map(|(i, l)| {
                let boost = if self.held.contains_key(&i) {
                    HOLD_BOOST
                } else {
                    1.0
                };
                let p = priority(l, camera, frustum) * boost;
                (p > 0.0).then_some((p, i))
            })
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut used = 0;
        let mut keep: Vec<usize> = Vec::new();
        for &(_, i) in &ranked {
            let count = view_count(&lights[i]);
            if used + count <= capacity {
                used += count;
                keep.push(i);
            }
        }
        for &i in &keep {
            if let Some(h) = self.held.get_mut(&i) {
                h.selected = frame;
            }
        }
        // Lights that dropped out recently keep their views while they fit.
        let mut held_over: Vec<usize> = self
            .held
            .iter()
            .filter(|(i, h)| !keep.contains(i) && frame - h.selected <= HOLD_FRAMES)
            .map(|(&i, _)| i)
            .collect();
        held_over.retain(|&i| {
            let count = self.held[&i].count;
            let fits = used + count <= capacity;
            if fits {
                used += count;
            }
            fits
        });
        keep.extend(held_over);
        self.held.retain(|i, _| keep.contains(i));
        // New lights take free runs of indices, point lights first.
        let mut new: Vec<usize> = keep
            .iter()
            .copied()
            .filter(|i| !self.held.contains_key(i))
            .collect();
        new.sort_by_key(|&i| (std::cmp::Reverse(view_count(&lights[i])), i));
        for &i in &new {
            let count = view_count(&lights[i]);
            let first = match self.free_run(count) {
                Some(first) => first,
                None => {
                    self.pack();
                    self.free_run(count).expect("the selection fits the views")
                }
            };
            self.held.insert(
                i,
                Held {
                    first,
                    count,
                    selected: frame,
                },
            );
        }
        // The views.
        let len = self
            .held
            .values()
            .map(|h| h.first + h.count)
            .max()
            .unwrap_or(0);
        let mut views = vec![unused_view(); len as usize];
        let mut first = vec![NO_SHADOW; lights.len()];
        for (&i, h) in &self.held {
            first[i] = h.first;
            for (k, view) in lights[i].shadow_views().into_iter().enumerate() {
                views[h.first as usize + k] = view;
            }
        }
        Assignment { first, views }
    }

    /// The first index of `count` free view indices in a row.
    fn free_run(&self, count: u32) -> Option<u32> {
        let mut taken = [false; MAX_SHADOW_VIEWS as usize];
        for h in self.held.values() {
            for k in h.first..h.first + h.count {
                taken[k as usize] = true;
            }
        }
        (0..=MAX_SHADOW_VIEWS.saturating_sub(count))
            .find(|&first| (first..first + count).all(|k| !taken[k as usize]))
    }

    /// Pack the held lights from index 0, in their current order.
    fn pack(&mut self) {
        let mut order: Vec<(u32, usize)> = self.held.iter().map(|(&i, h)| (h.first, i)).collect();
        order.sort_unstable();
        let mut next = 0;
        for (_, i) in order {
            let h = self.held.get_mut(&i).expect("held");
            h.first = next;
            next += h.count;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_math::Mat4;

    fn frustum(eye: Vec3, target: Vec3) -> Frustum {
        let view = Mat4::look_at_rh(eye, target, Vec3::Y);
        let projection = Mat4::perspective_rh(60f32.to_radians(), 16.0 / 9.0, 0.1, 1000.0);
        Frustum::from_view_projection(&(projection * view))
    }

    fn point(x: f32, z: f32) -> LocalLight {
        LocalLight {
            shadows: true,
            ..LocalLight::point(Vec3::new(x, 1.0, z), 800.0, 5.0)
        }
    }

    fn spot(x: f32, z: f32) -> LocalLight {
        LocalLight {
            shape: LightShape::Spot {
                direction: Vec3::NEG_Y,
                inner: 0.3,
                outer: 0.5,
            },
            ..point(x, z)
        }
    }

    /// Lights in a row ahead of a camera at the origin looking down −Z.
    fn row(n: usize) -> Vec<LocalLight> {
        row_from(n, 4.0)
    }

    /// As `row`, the first `start` metres ahead (beyond 5 m, their ranges stay ahead).
    fn row_from(n: usize, start: f32) -> Vec<LocalLight> {
        (0..n)
            .map(|k| point(0.0, -start - 3.0 * k as f32))
            .collect()
    }

    fn looking_ahead() -> (Vec3, Frustum) {
        let eye = Vec3::new(0.0, 1.0, 0.0);
        (eye, frustum(eye, Vec3::new(0.0, 1.0, -10.0)))
    }

    #[test]
    fn the_nearest_lights_get_the_views() {
        let lights = row(14);
        let (eye, f) = looking_ahead();
        let a = ShadowViews::new().assign(&lights, eye, &f);
        // Ten point lights fill 60 of the 64 views; the four left fit no seventh face set.
        let with: Vec<usize> = (0..14).filter(|&i| a.first[i] != NO_SHADOW).collect();
        assert_eq!(with, (0..10).collect::<Vec<_>>());
        assert_eq!(a.views.len(), 60);
        // Each light's six faces follow its first index.
        for i in 0..10 {
            let f0 = a.first[i] as usize;
            assert_eq!(a.views[f0..f0 + 6], lights[i].shadow_views()[..]);
        }
    }

    #[test]
    fn spot_lights_fill_what_point_lights_leave() {
        let mut lights = row(11);
        lights.extend((0..6).map(|k| spot(1.0, -40.0 - k as f32)));
        let (eye, f) = looking_ahead();
        let a = ShadowViews::new().assign(&lights, eye, &f);
        let points = (0..11).filter(|&i| a.first[i] != NO_SHADOW).count();
        let spots = (11..17).filter(|&i| a.first[i] != NO_SHADOW).count();
        assert_eq!(
            (points, spots),
            (10, 4),
            "60 views of points, the last 4 to spots"
        );
    }

    #[test]
    fn lights_out_of_view_get_none() {
        let mut lights = row(2);
        lights.push(point(0.0, 30.0)); // behind the camera, beyond its range
        lights.push(LocalLight {
            shadows: false,
            ..point(0.0, -5.0)
        });
        let (eye, f) = looking_ahead();
        let a = ShadowViews::new().assign(&lights, eye, &f);
        assert_ne!(a.first[0], NO_SHADOW);
        assert_ne!(a.first[1], NO_SHADOW);
        assert_eq!(a.first[2], NO_SHADOW, "its range does not reach the view");
        assert_eq!(a.first[3], NO_SHADOW, "casts no shadows");
    }

    #[test]
    fn brighter_lights_rank_higher_at_the_same_coverage() {
        let (eye, f) = looking_ahead();
        let dim = point(0.0, -10.0);
        let bright = LocalLight {
            lumens: 3200.0,
            ..dim
        };
        assert!(priority(&bright, eye, &f) > priority(&dim, eye, &f));
        let near = point(0.0, -6.0);
        assert!(priority(&near, eye, &f) > priority(&dim, eye, &f));
    }

    #[test]
    fn held_lights_keep_their_indices_while_others_come_and_go() {
        let (eye, f) = looking_ahead();
        let mut views = ShadowViews::new();
        let mut lights = row(6);
        let a = views.assign(&lights, eye, &f);
        // The second light stops casting shadows; the others keep their indices and views.
        lights[1].shadows = false;
        let b = views.assign(&lights, eye, &f);
        for i in [0, 2, 3, 4, 5] {
            assert_eq!(a.first[i], b.first[i]);
        }
        assert_eq!(b.first[1], NO_SHADOW);
        let gap = a.first[1] as usize;
        for view in &b.views[gap..gap + 6] {
            assert_eq!(*view, unused_view(), "its indices forget their pages");
        }
        // A new spot light takes the first free index, in the gap.
        lights.push(spot(0.5, -8.0));
        let c = views.assign(&lights, eye, &f);
        assert_eq!(c.first[6], a.first[1]);
        for i in [0, 2, 3, 4, 5] {
            assert_eq!(a.first[i], c.first[i]);
        }
    }

    #[test]
    fn close_priorities_do_not_trade_views_as_the_camera_moves() {
        // Eleven lights for ten sets of views: the last two are at about the same distance, and
        // a small camera step makes the one without views slightly nearer.
        let mut lights = row(10);
        lights.push(point(0.4, -4.0 - 3.0 * 9.0));
        let mut views = ShadowViews::new();
        let (eye, f) = looking_ahead();
        let a = views.assign(&lights, eye, &f);
        let holder = if a.first[9] != NO_SHADOW { 9 } else { 10 };
        let other = 19 - holder;
        let step = lights[other].position - lights[holder].position;
        let eye2 = eye + step.normalize() * 0.3;
        let f2 = frustum(eye2, eye2 + Vec3::new(0.0, 0.0, -10.0));
        assert!(
            priority(&lights[other], eye2, &f2) > priority(&lights[holder], eye2, &f2),
            "the step favours the other light"
        );
        for _ in 0..100 {
            let b = views.assign(&lights, eye2, &f2);
            assert_eq!(b.first[holder], a.first[holder]);
            assert_eq!(b.first[other], NO_SHADOW);
        }
    }

    #[test]
    fn a_walk_down_a_corridor_of_lights_hands_views_on_steadily() {
        // Rows of three point lights, 3 m apart, for ten sets of views: one on each wall and a
        // dimmer one in the middle, so the rows rank twin, twin, middle, and the tenth set falls
        // between twins as near as each other. The camera walks at 2 m/s (60 frames a second,
        // 20 s), swaying 0.3 m from side to side once a second, so the twins keep trading the
        // lead.
        let lights: Vec<LocalLight> = (0..60)
            .map(|k| {
                let light = point(1.5 * (k % 3) as f32 - 1.5, -3.0 * (k / 3) as f32);
                if k % 3 == 1 {
                    LocalLight {
                        lumens: 200.0,
                        ..light
                    }
                } else {
                    light
                }
            })
            .collect();
        let mut views = ShadowViews::new();
        let mut last: Vec<u32> = vec![NO_SHADOW; lights.len()];
        let mut changes = vec![0u32; lights.len()];
        for frame in 0..1200 {
            let t = frame as f32 / 60.0;
            let eye = Vec3::new(0.3 * (std::f32::consts::TAU * t).sin(), 1.0, -2.0 * t);
            let f = frustum(eye, eye + Vec3::new(0.0, 0.0, -10.0));
            let a = views.assign(&lights, eye, &f);
            // The four lights that matter most always have views.
            let mut ranked: Vec<usize> = (0..lights.len())
                .filter(|&i| priority(&lights[i], eye, &f) > 0.0)
                .collect();
            ranked.sort_by(|&x, &y| {
                priority(&lights[y], eye, &f).total_cmp(&priority(&lights[x], eye, &f))
            });
            for &i in ranked.iter().take(4) {
                assert_ne!(
                    a.first[i], NO_SHADOW,
                    "frame {frame}: light {i} has no views"
                );
            }
            for i in 0..lights.len() {
                changes[i] += u32::from(a.first[i] != last[i]);
            }
            last = a.first;
        }
        // Each light gains its views once and loses them once, on the same indices throughout.
        // Without the hysteresis the twins trade views at every sway.
        for (i, &c) in changes.iter().enumerate() {
            assert!(c <= 2, "light {i}: its views changed {c} times");
        }
    }

    #[test]
    fn a_light_that_leaves_the_view_keeps_its_views_for_a_while() {
        let lights = row_from(3, 8.0);
        let mut views = ShadowViews::new();
        let (eye, f) = looking_ahead();
        let a = views.assign(&lights, eye, &f);
        // Turn round: no light reaches the view.
        let back = frustum(eye, eye + Vec3::new(0.0, 0.0, 10.0));
        for frame in 1..=HOLD_FRAMES {
            let b = views.assign(&lights, eye, &back);
            assert_eq!(b.first, a.first, "frame {frame}: held over");
        }
        let c = views.assign(&lights, eye, &back);
        assert!(c.first.iter().all(|&f| f == NO_SHADOW));
        assert!(c.views.is_empty());
    }

    #[test]
    fn held_over_views_go_to_lights_that_need_them() {
        // Ten lights hold every set of views, then the camera turns to ten others.
        let mut lights = row_from(10, 8.0);
        lights.extend((0..10).map(|k| point(0.0, 8.0 + 3.0 * k as f32)));
        let mut views = ShadowViews::new();
        let (eye, f) = looking_ahead();
        views.assign(&lights, eye, &f);
        let back = frustum(eye, eye + Vec3::new(0.0, 0.0, 10.0));
        let b = views.assign(&lights, eye, &back);
        assert!((0..10).all(|i| b.first[i] == NO_SHADOW));
        assert!((10..20).all(|i| b.first[i] != NO_SHADOW));
    }

    #[test]
    fn scattered_free_indices_are_packed_for_a_point_light() {
        // Spot lights take every index, then every other one goes: 32 free, none in a row.
        let mut lights: Vec<LocalLight> =
            (0..64).map(|k| spot(0.0, -3.0 - 0.1 * k as f32)).collect();
        let mut views = ShadowViews::new();
        let (eye, f) = looking_ahead();
        views.assign(&lights, eye, &f);
        for k in (0..64).step_by(2) {
            lights[k].shadows = false;
        }
        views.assign(&lights, eye, &f);
        lights.push(point(0.0, -2.5));
        let a = views.assign(&lights, eye, &f);
        let p = a.first[64];
        assert_ne!(p, NO_SHADOW, "the near point light gets views");
        let mut taken = [0u32; 64];
        for (i, &first) in a.first.iter().enumerate() {
            if first != NO_SHADOW {
                for k in first..first + view_count(&lights[i]) {
                    taken[k as usize] += 1;
                }
            }
        }
        assert!(taken.iter().all(|&t| t <= 1), "no index is shared");
    }
}
