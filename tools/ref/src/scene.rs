//! Scenes: shapes with materials and optional emission, punctual and directional lights, and a
//! uniform sky; light sampling with the densities MIS needs.
//!
//! Units: lengths in metres; emission and sky in radiance, point lights in radiant intensity
//! (radiance × m² per steradian), directional lights in irradiance. The photometric engine
//! units (nits, candela, lux) map one to one per RGB channel.

use std::f64::consts::PI;

use fe_math::glam::DVec3;

use crate::bsdf::{Material, luminance};
use crate::geometry::{Bvh, Ray, Shape};
use crate::sampling::{
    Frame, Rng, cosine_hemisphere, cosine_hemisphere_pdf, uniform_cone, uniform_cone_pdf,
    uniform_sphere, uniform_triangle,
};

/// Light emitted by a surface: constant radiance from its front face (triangles: the
/// counter-clockwise side; spheres: outward), or both faces.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Emission {
    pub radiance: DVec3,
    pub two_sided: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointLight {
    pub position: DVec3,
    /// Radiant intensity per channel.
    pub intensity: DVec3,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DirectionalLight {
    /// Unit direction towards the light.
    pub direction: DVec3,
    /// Irradiance on a surface facing the light.
    pub irradiance: DVec3,
}

/// Builds a [`Scene`].
#[derive(Debug, Clone, Default)]
pub struct SceneBuilder {
    shapes: Vec<Shape>,
    materials: Vec<Material>,
    emission: Vec<Option<Emission>>,
    point_lights: Vec<PointLight>,
    directional_lights: Vec<DirectionalLight>,
    sky: Option<DVec3>,
}

impl SceneBuilder {
    pub fn new() -> SceneBuilder {
        SceneBuilder::default()
    }

    pub fn shape(
        &mut self,
        shape: Shape,
        material: Material,
        emission: Option<Emission>,
    ) -> &mut Self {
        self.shapes.push(shape);
        self.materials.push(material);
        self.emission.push(emission);
        self
    }

    pub fn sphere(&mut self, center: DVec3, radius: f64, material: Material) -> &mut Self {
        self.shape(Shape::Sphere { center, radius }, material, None)
    }

    /// A planar quad `a b c d` (counter-clockwise front face) as two triangles.
    pub fn quad(
        &mut self,
        [a, b, c, d]: [DVec3; 4],
        material: Material,
        emission: Option<Emission>,
    ) -> &mut Self {
        self.shape(Shape::Triangle { p: [a, b, c] }, material, emission);
        self.shape(Shape::Triangle { p: [a, c, d] }, material, emission)
    }

    pub fn point_light(&mut self, position: DVec3, intensity: DVec3) -> &mut Self {
        self.point_lights.push(PointLight {
            position,
            intensity,
        });
        self
    }

    pub fn directional_light(&mut self, direction: DVec3, irradiance: DVec3) -> &mut Self {
        self.directional_lights.push(DirectionalLight {
            direction: direction.normalize(),
            irradiance,
        });
        self
    }

    /// A uniform environment of this radiance in every direction no shape covers.
    pub fn sky(&mut self, radiance: DVec3) -> &mut Self {
        self.sky = Some(radiance);
        self
    }

    pub fn build(&self) -> Scene {
        let mut emissive = Vec::new();
        let mut cdf = Vec::new();
        let mut total = 0.0;
        for (i, e) in self.emission.iter().enumerate() {
            if let Some(e) = e {
                let sides = if e.two_sided { 2.0 } else { 1.0 };
                let weight = self.shapes[i].area() * luminance(e.radiance).max(1e-12) * sides;
                total += weight;
                emissive.push(i);
                cdf.push(total);
            }
        }
        Scene {
            bvh: Bvh::build(&self.shapes),
            shapes: self.shapes.clone(),
            materials: self.materials.clone(),
            emission: self.emission.clone(),
            point_lights: self.point_lights.clone(),
            directional_lights: self.directional_lights.clone(),
            sky: self.sky,
            emissive,
            emissive_cdf: cdf,
            emissive_total: total,
        }
    }
}

/// A finished scene, ready to render.
#[derive(Debug, Clone)]
pub struct Scene {
    shapes: Vec<Shape>,
    materials: Vec<Material>,
    emission: Vec<Option<Emission>>,
    point_lights: Vec<PointLight>,
    directional_lights: Vec<DirectionalLight>,
    sky: Option<DVec3>,
    bvh: Bvh,
    emissive: Vec<usize>,
    emissive_cdf: Vec<f64>,
    emissive_total: f64,
}

/// A surface hit.
#[derive(Debug, Clone, Copy)]
pub struct Hit {
    pub t: f64,
    pub point: DVec3,
    /// Geometric normal (front face / outward), unit length.
    pub normal: DVec3,
    pub shape: usize,
}

/// A light sample seen from a shading point.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LightSample {
    /// World direction towards the light.
    pub wi: DVec3,
    /// Incident radiance (delta lights: irradiance-like value, see `delta`).
    pub radiance: DVec3,
    /// Solid-angle density including the light choice; delta lights: the choice probability.
    pub pdf: f64,
    /// Distance to the light (infinite for sky and directional lights).
    pub distance: f64,
    /// Punctual or directional: cannot be hit by BSDF sampling, so no MIS.
    pub delta: bool,
}

/// A small offset that moves ray origins off surfaces at the scale of `p`.
pub(crate) fn epsilon(p: DVec3) -> f64 {
    1e-9 * (1.0 + p.abs().max_element())
}

impl Scene {
    pub fn material(&self, shape: usize) -> &Material {
        &self.materials[shape]
    }

    pub fn emission(&self, shape: usize) -> Option<&Emission> {
        self.emission[shape].as_ref()
    }

    pub fn sky(&self) -> Option<DVec3> {
        self.sky
    }

    pub fn shape_count(&self) -> usize {
        self.shapes.len()
    }

    pub fn shape(&self, index: usize) -> &Shape {
        &self.shapes[index]
    }

    pub fn point_lights(&self) -> &[PointLight] {
        &self.point_lights
    }

    pub fn directional_lights(&self) -> &[DirectionalLight] {
        &self.directional_lights
    }

    pub fn intersect(&self, ray: &Ray) -> Option<Hit> {
        self.bvh
            .intersect(&self.shapes, ray, 0.0, f64::INFINITY)
            .map(|(shape, h)| Hit {
                t: h.t,
                point: ray.at(h.t),
                normal: h.normal,
                shape,
            })
    }

    pub fn occluded(&self, ray: &Ray, t_max: f64) -> bool {
        self.bvh.occluded(&self.shapes, ray, 0.0, t_max)
    }

    /// Radiance emitted by `shape` at a point with geometric `normal` towards `to_viewer`.
    pub fn emitted(&self, shape: usize, normal: DVec3, to_viewer: DVec3) -> DVec3 {
        match &self.emission[shape] {
            Some(e) if e.two_sided || normal.dot(to_viewer) > 0.0 => e.radiance,
            _ => DVec3::ZERO,
        }
    }

    fn light_count(&self) -> usize {
        self.point_lights.len()
            + self.directional_lights.len()
            + usize::from(self.sky.is_some())
            + usize::from(!self.emissive.is_empty())
    }

    pub fn has_lights(&self) -> bool {
        self.light_count() > 0
    }

    /// Samples a light from point `p` with shading normal `n` (facing the viewer). Lights are
    /// chosen uniformly; emissive shapes are one light, chosen among by power.
    pub(crate) fn sample_light(&self, p: DVec3, n: DVec3, rng: &mut Rng) -> Option<LightSample> {
        // Always four numbers, so paths stay aligned across settings.
        let u_light = rng.next_f64();
        let u = rng.next2();
        let u_pick = rng.next_f64();
        let count = self.light_count();
        if count == 0 {
            return None;
        }
        let choice_pdf = 1.0 / count as f64;
        let mut index = ((u_light * count as f64) as usize).min(count - 1);
        if index < self.point_lights.len() {
            let light = &self.point_lights[index];
            let to = light.position - p;
            let d2 = to.length_squared();
            let distance = d2.sqrt();
            return Some(LightSample {
                wi: to / distance,
                radiance: light.intensity / d2,
                pdf: choice_pdf,
                distance,
                delta: true,
            });
        }
        index -= self.point_lights.len();
        if index < self.directional_lights.len() {
            let light = &self.directional_lights[index];
            return Some(LightSample {
                wi: light.direction,
                radiance: light.irradiance,
                pdf: choice_pdf,
                distance: f64::INFINITY,
                delta: true,
            });
        }
        index -= self.directional_lights.len();
        if let Some(sky) = self.sky
            && index == 0
        {
            // Cosine-weighted about the normal: matches the diffuse lobe.
            let local = cosine_hemisphere(u);
            return Some(LightSample {
                wi: Frame::new(n).to_world(local),
                radiance: sky,
                pdf: choice_pdf * cosine_hemisphere_pdf(local.z),
                distance: f64::INFINITY,
                delta: false,
            });
        }
        // Emissive shapes, by power.
        let target = u_pick * self.emissive_total;
        let k = self
            .emissive_cdf
            .partition_point(|c| *c <= target)
            .min(self.emissive.len() - 1);
        let shape = self.emissive[k];
        let pick_pdf = self.emissive_weight(k) / self.emissive_total;
        let (point, normal, shape_pdf) = self.sample_shape(shape, p, u)?;
        let to = point - p;
        let distance = to.length();
        if distance <= 0.0 {
            return None;
        }
        let wi = to / distance;
        let radiance = self.emitted(shape, normal, -wi);
        if radiance == DVec3::ZERO || shape_pdf <= 0.0 {
            return None;
        }
        Some(LightSample {
            wi,
            radiance,
            pdf: choice_pdf * pick_pdf * shape_pdf,
            distance,
            delta: false,
        })
    }

    fn emissive_weight(&self, k: usize) -> f64 {
        self.emissive_cdf[k]
            - if k == 0 {
                0.0
            } else {
                self.emissive_cdf[k - 1]
            }
    }

    /// A point on `shape` seen from `p`: (point, normal, solid-angle pdf at `p`).
    fn sample_shape(&self, shape: usize, p: DVec3, u: [f64; 2]) -> Option<(DVec3, DVec3, f64)> {
        match self.shapes[shape] {
            Shape::Sphere { center, radius } => {
                let to_center = center - p;
                let d2 = to_center.length_squared();
                if d2 > radius * radius * (1.0 + 1e-9) {
                    // Outside: uniform over the cone the sphere subtends.
                    let sin2 = radius * radius / d2;
                    let one_minus_cos = sin2 / (1.0 + (1.0 - sin2).max(0.0).sqrt());
                    let d = d2.sqrt();
                    let wi = Frame::new(to_center / d).to_world(uniform_cone(u, one_minus_cos));
                    let ray = Ray { origin: p, dir: wi };
                    let t = self.shapes[shape]
                        .intersect(&ray, 0.0, f64::INFINITY)
                        .map_or(d, |h| h.t);
                    let point = ray.at(t);
                    Some((
                        point,
                        (point - center) / radius,
                        uniform_cone_pdf(one_minus_cos),
                    ))
                } else {
                    // Inside (or on): uniform over the area.
                    let normal = uniform_sphere(u);
                    let point = center + normal * radius;
                    let pdf =
                        area_to_solid_angle(1.0 / self.shapes[shape].area(), p, point, normal);
                    Some((point, normal, pdf))
                }
            }
            Shape::Triangle { p: tri } => {
                let (b1, b2) = uniform_triangle(u);
                let point = tri[0] * (1.0 - b1 - b2) + tri[1] * b1 + tri[2] * b2;
                let normal = (tri[1] - tri[0]).cross(tri[2] - tri[0]).normalize();
                let pdf = area_to_solid_angle(1.0 / self.shapes[shape].area(), p, point, normal);
                Some((point, normal, pdf))
            }
        }
    }

    /// The density with which [`Scene::sample_light`] picks the emitter point `hit` seen from
    /// `p` (for MIS weights of BSDF-sampled hits).
    pub(crate) fn emitter_pdf(&self, p: DVec3, hit: &Hit) -> f64 {
        let Some(k) = self.emissive.iter().position(|s| *s == hit.shape) else {
            return 0.0;
        };
        let pick = self.emissive_weight(k) / self.emissive_total;
        let shape_pdf = match self.shapes[hit.shape] {
            Shape::Sphere { center, radius } => {
                let d2 = (center - p).length_squared();
                if d2 > radius * radius * (1.0 + 1e-9) {
                    let sin2 = radius * radius / d2;
                    uniform_cone_pdf(sin2 / (1.0 + (1.0 - sin2).max(0.0).sqrt()))
                } else {
                    area_to_solid_angle(
                        1.0 / self.shapes[hit.shape].area(),
                        p,
                        hit.point,
                        hit.normal,
                    )
                }
            }
            Shape::Triangle { .. } => area_to_solid_angle(
                1.0 / self.shapes[hit.shape].area(),
                p,
                hit.point,
                hit.normal,
            ),
        };
        shape_pdf / self.light_count() as f64 * pick
    }

    /// The density with which [`Scene::sample_light`] picks sky direction `wi` from a point
    /// with shading normal `n`.
    pub(crate) fn sky_pdf(&self, n: DVec3, wi: DVec3) -> f64 {
        if self.sky.is_none() {
            return 0.0;
        }
        cosine_hemisphere_pdf(n.dot(wi)) / self.light_count() as f64
    }
}

/// Converts an area density at `q` (normal `n`) into a solid-angle density at `p`.
fn area_to_solid_angle(pdf_area: f64, p: DVec3, q: DVec3, n: DVec3) -> f64 {
    let to = q - p;
    let d2 = to.length_squared();
    let cos = n.dot(to).abs() / d2.sqrt();
    if cos <= 1e-12 {
        0.0
    } else {
        pdf_area * d2 / cos
    }
}

/// Uniform sky irradiance on an unoccluded surface: `π L`.
pub const fn sky_irradiance(radiance: f64) -> f64 {
    PI * radiance
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sampled light directions and `emitter_pdf` agree: the light pdf of a sampled point,
    /// recomputed from the hit, equals the sample's own pdf.
    #[test]
    fn light_pdfs_match_their_samplers() {
        let mut b = SceneBuilder::new();
        let glow = |r| {
            Some(Emission {
                radiance: DVec3::splat(r),
                two_sided: true,
            })
        };
        b.shape(
            Shape::Sphere {
                center: DVec3::new(0.0, 3.0, 0.0),
                radius: 0.5,
            },
            Material::Black,
            glow(4.0),
        );
        b.quad(
            [
                DVec3::new(-1.0, 2.0, -1.0),
                DVec3::new(1.0, 2.0, -1.0),
                DVec3::new(1.0, 2.0, 1.0),
                DVec3::new(-1.0, 2.0, 1.0),
            ],
            Material::Black,
            glow(1.0),
        );
        b.shape(
            Shape::Sphere {
                center: DVec3::ZERO,
                radius: 10.0,
            },
            Material::Black,
            glow(0.5),
        );
        let scene = b.build();
        let p = DVec3::new(0.2, 0.0, 0.1);
        let mut rng = Rng::for_sample(1, 2, 3);
        for _ in 0..500 {
            let Some(s) = scene.sample_light(p, DVec3::Y, &mut rng) else {
                continue;
            };
            let ray = Ray {
                origin: p,
                dir: s.wi,
            };
            let hit = scene
                .intersect(&ray)
                .expect("the sample points at an emitter");
            let shape_hit_at_sample = (hit.t - s.distance).abs() < 1e-6 * s.distance;
            if shape_hit_at_sample {
                let pdf = scene.emitter_pdf(p, &hit);
                assert!((pdf - s.pdf).abs() <= 1e-9 * s.pdf, "{pdf} vs {}", s.pdf);
            }
        }
    }
}
