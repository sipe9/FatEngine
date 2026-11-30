//! Rays, shapes (spheres and triangles) and a binned-SAH bounding volume hierarchy, all in
//! double precision.

use fe_math::glam::DVec3;

#[derive(Debug, Clone, Copy)]
pub struct Ray {
    pub origin: DVec3,
    /// Unit length.
    pub dir: DVec3,
}

impl Ray {
    pub fn at(&self, t: f64) -> DVec3 {
        self.origin + self.dir * t
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    Sphere {
        center: DVec3,
        radius: f64,
    },
    /// Counter-clockwise front face: the geometric normal is `(p1 - p0) × (p2 - p0)`.
    Triangle {
        p: [DVec3; 3],
    },
}

/// Where a ray meets a shape.
#[derive(Debug, Clone, Copy)]
pub struct ShapeHit {
    pub t: f64,
    /// The geometric normal (outward for spheres, front-face for triangles), unit length.
    pub normal: DVec3,
}

impl Shape {
    pub fn intersect(&self, ray: &Ray, t_min: f64, t_max: f64) -> Option<ShapeHit> {
        match *self {
            Shape::Sphere { center, radius } => {
                // Ray Tracing Gems ch. 7: the stable form of the quadratic.
                let oc = ray.origin - center;
                let b = oc.dot(ray.dir);
                let f = oc - b * ray.dir;
                let disc = radius * radius - f.length_squared();
                if disc < 0.0 {
                    return None;
                }
                let c = oc.length_squared() - radius * radius;
                let q = -b - disc.sqrt().copysign(b);
                let (mut t0, mut t1) = (c / q, q);
                if q == 0.0 {
                    (t0, t1) = (0.0, 0.0);
                }
                if t0 > t1 {
                    std::mem::swap(&mut t0, &mut t1);
                }
                let t = if t0 > t_min && t0 < t_max {
                    t0
                } else if t1 > t_min && t1 < t_max {
                    t1
                } else {
                    return None;
                };
                Some(ShapeHit {
                    t,
                    normal: (ray.at(t) - center) / radius,
                })
            }
            Shape::Triangle { p } => {
                // Möller–Trumbore.
                let e1 = p[1] - p[0];
                let e2 = p[2] - p[0];
                let pv = ray.dir.cross(e2);
                let det = e1.dot(pv);
                if det == 0.0 {
                    return None;
                }
                let inv = 1.0 / det;
                let tv = ray.origin - p[0];
                let u = tv.dot(pv) * inv;
                if !(0.0..=1.0).contains(&u) {
                    return None;
                }
                let qv = tv.cross(e1);
                let v = ray.dir.dot(qv) * inv;
                if v < 0.0 || u + v > 1.0 {
                    return None;
                }
                let t = e2.dot(qv) * inv;
                if t <= t_min || t >= t_max {
                    return None;
                }
                Some(ShapeHit {
                    t,
                    normal: e1.cross(e2).normalize(),
                })
            }
        }
    }

    pub fn bounds(&self) -> Aabb {
        match *self {
            Shape::Sphere { center, radius } => Aabb {
                min: center - DVec3::splat(radius),
                max: center + DVec3::splat(radius),
            },
            Shape::Triangle { p } => Aabb {
                min: p[0].min(p[1]).min(p[2]),
                max: p[0].max(p[1]).max(p[2]),
            },
        }
    }

    pub fn area(&self) -> f64 {
        match *self {
            Shape::Sphere { radius, .. } => 4.0 * std::f64::consts::PI * radius * radius,
            Shape::Triangle { p } => 0.5 * (p[1] - p[0]).cross(p[2] - p[0]).length(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: DVec3,
    pub max: DVec3,
}

impl Aabb {
    pub const EMPTY: Aabb = Aabb {
        min: DVec3::splat(f64::INFINITY),
        max: DVec3::splat(f64::NEG_INFINITY),
    };

    pub fn union(self, other: Aabb) -> Aabb {
        Aabb {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    pub fn grow(self, p: DVec3) -> Aabb {
        Aabb {
            min: self.min.min(p),
            max: self.max.max(p),
        }
    }

    pub fn centroid(&self) -> DVec3 {
        (self.min + self.max) * 0.5
    }

    pub fn surface_area(&self) -> f64 {
        let e = (self.max - self.min).max(DVec3::ZERO);
        2.0 * (e.x * e.y + e.y * e.z + e.z * e.x)
    }

    /// Slab test; `inv_dir` is `1 / ray.dir` per axis.
    fn hit(&self, origin: DVec3, inv_dir: DVec3, t_max: f64) -> Option<f64> {
        let t0 = (self.min - origin) * inv_dir;
        let t1 = (self.max - origin) * inv_dir;
        let near = t0.min(t1).max_element().max(0.0);
        let far = t0.max(t1).min_element().min(t_max);
        // NaN (0 · ∞ on a slab plane) compares false: treated as a hit, conservatively.
        if near > far { None } else { Some(near) }
    }
}

#[derive(Debug, Clone, Copy)]
struct Node {
    bounds: Aabb,
    /// Leaf: first primitive in `order`; inner: index of the left child (right is +1).
    start: u32,
    /// Primitives in a leaf; 0 for inner nodes.
    count: u32,
}

/// A bounding volume hierarchy over shapes (binned SAH, 16 bins).
#[derive(Debug, Clone, Default)]
pub struct Bvh {
    nodes: Vec<Node>,
    /// Shape indices in leaf order.
    order: Vec<u32>,
}

const BINS: usize = 16;
const TRAVERSAL_COST: f64 = 1.0;

impl Bvh {
    pub fn build(shapes: &[Shape]) -> Bvh {
        let mut bvh = Bvh {
            nodes: Vec::new(),
            order: (0..u32::try_from(shapes.len()).expect("fewer than 2^32 shapes")).collect(),
        };
        if shapes.is_empty() {
            return bvh;
        }
        let bounds: Vec<Aabb> = shapes.iter().map(Shape::bounds).collect();
        bvh.nodes.push(Node {
            bounds: Aabb::EMPTY,
            start: 0,
            count: 0,
        });
        bvh.split(0, 0, shapes.len(), &bounds);
        bvh
    }

    fn split(&mut self, node: usize, start: usize, end: usize, bounds: &[Aabb]) {
        let items = &mut self.order[start..end];
        let node_bounds = items
            .iter()
            .fold(Aabb::EMPTY, |a, i| a.union(bounds[*i as usize]));
        let centroids = items
            .iter()
            .fold(Aabb::EMPTY, |a, i| a.grow(bounds[*i as usize].centroid()));
        let count = end - start;
        let leaf = |nodes: &mut Vec<Node>| {
            nodes[node] = Node {
                bounds: node_bounds,
                start: u32::try_from(start).unwrap_or(u32::MAX),
                count: u32::try_from(count).unwrap_or(u32::MAX),
            };
        };
        let extent = centroids.max - centroids.min;
        let axis = if extent.x >= extent.y && extent.x >= extent.z {
            0
        } else if extent.y >= extent.z {
            1
        } else {
            2
        };
        if count <= 2 || extent[axis] <= 0.0 {
            leaf(&mut self.nodes);
            return;
        }
        // Bin centroids along the widest axis and pick the cheapest SAH plane.
        let lo = centroids.min[axis];
        let scale = BINS as f64 / extent[axis];
        let bin_of = |i: u32| -> usize {
            (((bounds[i as usize].centroid()[axis] - lo) * scale) as usize).min(BINS - 1)
        };
        let mut bin_bounds = [Aabb::EMPTY; BINS];
        let mut bin_counts = [0usize; BINS];
        for i in items.iter() {
            let b = bin_of(*i);
            bin_bounds[b] = bin_bounds[b].union(bounds[*i as usize]);
            bin_counts[b] += 1;
        }
        let mut best = (f64::INFINITY, 0);
        for plane in 1..BINS {
            let (l, lc) = (0..plane).fold((Aabb::EMPTY, 0), |(a, c), b| {
                (a.union(bin_bounds[b]), c + bin_counts[b])
            });
            let (r, rc) = (plane..BINS).fold((Aabb::EMPTY, 0), |(a, c), b| {
                (a.union(bin_bounds[b]), c + bin_counts[b])
            });
            if lc == 0 || rc == 0 {
                continue;
            }
            let cost = l.surface_area() * lc as f64 + r.surface_area() * rc as f64;
            if cost < best.0 {
                best = (cost, plane);
            }
        }
        let leaf_cost = node_bounds.surface_area() * count as f64;
        if best.0 + TRAVERSAL_COST * node_bounds.surface_area() >= leaf_cost && count <= 8 {
            leaf(&mut self.nodes);
            return;
        }
        if best.0.is_infinite() {
            leaf(&mut self.nodes);
            return;
        }
        // Partition (stable for determinism).
        let (mut left, mut right): (Vec<u32>, Vec<u32>) =
            items.iter().partition(|i| bin_of(**i) < best.1);
        let mid = start + left.len();
        left.append(&mut right);
        self.order[start..end].copy_from_slice(&left);
        let child = self.nodes.len();
        self.nodes[node] = Node {
            bounds: node_bounds,
            start: u32::try_from(child).unwrap_or(u32::MAX),
            count: 0,
        };
        let empty = Node {
            bounds: Aabb::EMPTY,
            start: 0,
            count: 0,
        };
        self.nodes.push(empty);
        self.nodes.push(empty);
        self.split(child, start, mid, bounds);
        self.split(child + 1, mid, end, bounds);
    }

    /// The closest hit in `(t_min, t_max)`: (shape index, hit).
    pub fn intersect(
        &self,
        shapes: &[Shape],
        ray: &Ray,
        t_min: f64,
        t_max: f64,
    ) -> Option<(usize, ShapeHit)> {
        let mut best: Option<(usize, ShapeHit)> = None;
        let mut closest = t_max;
        self.walk(ray, t_max, |index, limit| {
            if let Some(hit) = shapes[index].intersect(ray, t_min, closest) {
                closest = hit.t;
                best = Some((index, hit));
            }
            *limit = closest;
            false
        });
        best
    }

    /// Whether anything is hit in `(t_min, t_max)`.
    pub fn occluded(&self, shapes: &[Shape], ray: &Ray, t_min: f64, t_max: f64) -> bool {
        let mut hit = false;
        self.walk(ray, t_max, |index, _| {
            hit = shapes[index].intersect(ray, t_min, t_max).is_some();
            hit
        });
        hit
    }

    /// Visits the shapes in leaves the ray reaches before `limit`; `visit` may lower the
    /// limit and returns `true` to stop.
    fn walk(&self, ray: &Ray, t_max: f64, mut visit: impl FnMut(usize, &mut f64) -> bool) {
        if self.nodes.is_empty() {
            return;
        }
        let inv = ray.dir.recip();
        let mut limit = t_max;
        let mut stack: Vec<u32> = Vec::with_capacity(64);
        stack.push(0);
        while let Some(index) = stack.pop() {
            let node = self.nodes[index as usize];
            if node.bounds.hit(ray.origin, inv, limit).is_none() {
                continue;
            }
            if node.count > 0 {
                for i in node.start..node.start + node.count {
                    if visit(self.order[i as usize] as usize, &mut limit) {
                        return;
                    }
                }
            } else {
                // Visit the nearer child first.
                let (a, b) = (node.start, node.start + 1);
                let da = self.nodes[a as usize].bounds.hit(ray.origin, inv, limit);
                let db = self.nodes[b as usize].bounds.hit(ray.origin, inv, limit);
                let (first, second) = match (da, db) {
                    (Some(x), Some(y)) if y < x => (b, a),
                    _ => (a, b),
                };
                stack.push(second);
                stack.push(first);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sampling::{Rng, uniform_sphere};

    #[test]
    fn spheres_are_hit_from_outside_and_inside() {
        let s = Shape::Sphere {
            center: DVec3::new(0.0, 0.0, -5.0),
            radius: 1.0,
        };
        let ray = Ray {
            origin: DVec3::ZERO,
            dir: -DVec3::Z,
        };
        let hit = s.intersect(&ray, 0.0, f64::INFINITY).expect("hit");
        assert!((hit.t - 4.0).abs() < 1e-12);
        assert!((hit.normal - DVec3::Z).length() < 1e-12);
        let inside = Ray {
            origin: DVec3::new(0.0, 0.0, -5.0),
            dir: DVec3::X,
        };
        let hit = s
            .intersect(&inside, 0.0, f64::INFINITY)
            .expect("inside hit");
        assert!((hit.t - 1.0).abs() < 1e-12);
        assert!(s.intersect(&ray, 0.0, 3.0).is_none());
    }

    #[test]
    fn triangles_report_front_normals_and_edges() {
        let t = Shape::Triangle {
            p: [DVec3::ZERO, DVec3::X, DVec3::Y],
        };
        let down = Ray {
            origin: DVec3::new(0.25, 0.25, 1.0),
            dir: -DVec3::Z,
        };
        let hit = t.intersect(&down, 0.0, f64::INFINITY).expect("hit");
        assert!((hit.t - 1.0).abs() < 1e-12 && hit.normal == DVec3::Z);
        let outside = Ray {
            origin: DVec3::new(0.75, 0.75, 1.0),
            dir: -DVec3::Z,
        };
        assert!(t.intersect(&outside, 0.0, f64::INFINITY).is_none());
        assert!((t.area() - 0.5).abs() < 1e-15);
    }

    #[test]
    fn bvh_matches_brute_force() {
        let mut rng = Rng::for_sample(9, 0, 0);
        let mut shapes = Vec::new();
        for _ in 0..300 {
            let c = (DVec3::new(rng.next_f64(), rng.next_f64(), rng.next_f64()) - 0.5) * 20.0;
            if rng.next_f64() < 0.3 {
                shapes.push(Shape::Sphere {
                    center: c,
                    radius: 0.2 + rng.next_f64(),
                });
            } else {
                let p = [0, 1, 2].map(|_| c + uniform_sphere(rng.next2()) * 1.5);
                shapes.push(Shape::Triangle { p });
            }
        }
        let bvh = Bvh::build(&shapes);
        for _ in 0..2000 {
            let ray = Ray {
                origin: uniform_sphere(rng.next2()) * 30.0,
                dir: uniform_sphere(rng.next2()),
            };
            let brute = shapes
                .iter()
                .enumerate()
                .filter_map(|(i, s)| s.intersect(&ray, 0.0, f64::INFINITY).map(|h| (i, h.t)))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let fast = bvh
                .intersect(&shapes, &ray, 0.0, f64::INFINITY)
                .map(|(i, h)| (i, h.t));
            assert_eq!(brute, fast);
            assert_eq!(
                bvh.occluded(&shapes, &ray, 0.0, f64::INFINITY),
                brute.is_some()
            );
        }
    }
}
