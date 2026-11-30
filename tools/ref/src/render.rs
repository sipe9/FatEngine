//! The path tracer: unidirectional, next-event estimation and BSDF sampling combined with
//! MIS (power heuristic), Russian roulette after a minimum depth, and a per-pixel variance
//! estimate. Deterministic: each pixel sample has its own random stream, so the image is
//! bit-identical for any thread count.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use fe_math::glam::DVec3;

use crate::camera::Camera;
use crate::geometry::Ray;
use crate::sampling::{Frame, Rng, power_heuristic};
use crate::scene::{Scene, epsilon};

/// How light is gathered. The three must agree in expectation (a test checks it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// Light and BSDF sampling, combined with the power heuristic.
    Mis,
    /// Light sampling only (emitters hit by BSDF rays add nothing).
    LightOnly,
    /// BSDF sampling only (punctual and directional lights are invisible).
    BsdfOnly,
}

/// Which light paths count, by the number of surface interactions between the light and the
/// camera: 0 = emitters seen directly, 1 = direct lighting, 2+ = indirect. The GPU path
/// tracer's feature masks (direct only for shadows, indirect only for GI) mirror these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contributions {
    pub emitted: bool,
    pub direct: bool,
    pub indirect: bool,
}

impl Contributions {
    pub const ALL: Contributions = Contributions {
        emitted: true,
        direct: true,
        indirect: true,
    };

    fn includes(&self, bounces: u32) -> bool {
        match bounces {
            0 => self.emitted,
            1 => self.direct,
            _ => self.indirect,
        }
    }
}

/// Where in a pixel samples are taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFilter {
    /// Uniform over the pixel (box filter): the pixel's average radiance.
    Box,
    /// The pixel center only (matches a rasterizer without anti-aliasing; analytic tests).
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderSettings {
    pub width: u32,
    pub height: u32,
    /// Samples per pixel (at least 2 for a variance estimate).
    pub samples: u32,
    pub seed: u64,
    /// Most surface interactions per path.
    pub max_depth: u32,
    /// Russian roulette starts after this many interactions.
    pub roulette_depth: u32,
    pub strategy: Strategy,
    pub contributions: Contributions,
    pub filter: PixelFilter,
    /// Worker threads; 0 = one per core.
    pub threads: usize,
}

impl Default for RenderSettings {
    fn default() -> Self {
        RenderSettings {
            width: 128,
            height: 128,
            samples: 64,
            seed: 1,
            max_depth: 32,
            roulette_depth: 5,
            strategy: Strategy::Mis,
            contributions: Contributions::ALL,
            filter: PixelFilter::Box,
            threads: 0,
        }
    }
}

/// A rendered image: per-pixel mean radiance and the variance of that mean.
#[derive(Debug, Clone, PartialEq)]
pub struct Render {
    pub width: u32,
    pub height: u32,
    /// Linear radiance, rows top to bottom.
    pub mean: Vec<DVec3>,
    /// Variance of each pixel's mean (sample variance / samples).
    pub variance: Vec<DVec3>,
    /// Samples discarded because they were not finite (should be 0).
    pub invalid_samples: u64,
}

impl Render {
    pub fn pixel(&self, x: u32, y: u32) -> DVec3 {
        self.mean[(y * self.width + x) as usize]
    }

    /// The image average and its standard error.
    pub fn average(&self) -> (DVec3, DVec3) {
        let n = self.mean.len() as f64;
        let mean = self.mean.iter().copied().sum::<DVec3>() / n;
        let var = self.variance.iter().copied().sum::<DVec3>() / (n * n);
        (mean, var.max(DVec3::ZERO).map(f64::sqrt))
    }

    fn to_image(&self, values: &[DVec3]) -> fe_platform::exr::ImageF32 {
        let data = values
            .iter()
            .flat_map(|v| [v.x as f32, v.y as f32, v.z as f32, 1.0])
            .collect();
        fe_platform::exr::ImageF32::rgba(self.width, self.height, data)
    }

    /// Writes the mean as a linear `FLOAT` EXR (RGBA, alpha 1).
    pub fn save_exr(&self, path: &Path) -> std::io::Result<()> {
        let image = self.to_image(&self.mean);
        fe_platform::exr::save(path, &image, fe_platform::exr::ExrPixel::Float)
    }

    /// An 8-bit sRGB preview: radiance × 2^`exposure_ev`, clamped (for looking at, not for
    /// comparing; comparisons use the linear EXR).
    pub fn preview(&self, exposure_ev: f64) -> fe_platform::Image {
        let scale = exposure_ev.exp2();
        let encode = |v: f64| {
            let c = (v * scale).clamp(0.0, 1.0);
            let s = if c <= 0.003_130_8 {
                12.92 * c
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            };
            (s * 255.0).round() as u8
        };
        let rgba = self
            .mean
            .iter()
            .flat_map(|v| [encode(v.x), encode(v.y), encode(v.z), 255])
            .collect();
        fe_platform::Image {
            width: self.width,
            height: self.height,
            rgba,
        }
    }

    /// Writes the variance of the mean (what `fetools.golden` subtracts as noise).
    pub fn save_variance_exr(&self, path: &Path) -> std::io::Result<()> {
        let image = self.to_image(&self.variance);
        fe_platform::exr::save(path, &image, fe_platform::exr::ExrPixel::Float)
    }
}

/// Renders `scene` through `camera`.
pub fn render(scene: &Scene, camera: &Camera, settings: &RenderSettings) -> Render {
    let width = settings.width.max(1);
    let height = settings.height.max(1);
    let frame = camera.frame(width, height);
    let threads = if settings.threads == 0 {
        std::thread::available_parallelism().map_or(4, |n| n.get())
    } else {
        settings.threads
    }
    .min(height as usize);
    let next_row = AtomicUsize::new(0);
    let (sender, receiver) = mpsc::channel();
    std::thread::scope(|s| {
        for _ in 0..threads {
            let sender = sender.clone();
            let next_row = &next_row;
            s.spawn(move || {
                loop {
                    let y = next_row.fetch_add(1, Ordering::Relaxed);
                    if y >= height as usize {
                        break;
                    }
                    let mut row = Vec::with_capacity(width as usize);
                    for x in 0..width {
                        let pixel = u64::from(y as u32) * u64::from(width) + u64::from(x);
                        row.push(render_pixel(scene, &frame, settings, x, y as u32, pixel));
                    }
                    if sender.send((y, row)).is_err() {
                        break;
                    }
                }
            });
        }
    });
    drop(sender);
    let n = (width * height) as usize;
    let mut out = Render {
        width,
        height,
        mean: vec![DVec3::ZERO; n],
        variance: vec![DVec3::ZERO; n],
        invalid_samples: 0,
    };
    for (y, row) in receiver {
        for (x, (mean, variance, invalid)) in row.into_iter().enumerate() {
            let i = y * width as usize + x;
            out.mean[i] = mean;
            out.variance[i] = variance;
            out.invalid_samples += invalid;
        }
    }
    out
}

fn render_pixel(
    scene: &Scene,
    frame: &crate::camera::CameraFrame,
    settings: &RenderSettings,
    x: u32,
    y: u32,
    pixel: u64,
) -> (DVec3, DVec3, u64) {
    // Welford's running mean and sum of squared deviations.
    let mut mean = DVec3::ZERO;
    let mut m2 = DVec3::ZERO;
    let mut count = 0u32;
    let mut invalid = 0;
    for sample in 0..settings.samples.max(1) {
        let mut rng = Rng::for_sample(settings.seed, pixel, u64::from(sample));
        let (dx, dy) = match settings.filter {
            PixelFilter::Box => (rng.next_f64(), rng.next_f64()),
            PixelFilter::Center => (0.5, 0.5),
        };
        let ray = frame.ray(f64::from(x) + dx, f64::from(y) + dy);
        let l = radiance(scene, ray, settings, &mut rng);
        if !l.is_finite() {
            invalid += 1;
            continue;
        }
        count += 1;
        let delta = l - mean;
        mean += delta / f64::from(count);
        m2 += delta * (l - mean);
    }
    let variance = if count > 1 {
        m2 / (f64::from(count - 1) * f64::from(count))
    } else {
        DVec3::ZERO
    };
    (mean, variance, invalid)
}

/// Offsets `p` off the surface towards the side of `dir` (geometric normal `n`).
fn spawn(p: DVec3, n: DVec3, dir: DVec3) -> Ray {
    let side = if n.dot(dir) >= 0.0 { n } else { -n };
    Ray {
        origin: p + side * epsilon(p),
        dir,
    }
}

/// One path's radiance estimate.
fn radiance(scene: &Scene, mut ray: Ray, settings: &RenderSettings, rng: &mut Rng) -> DVec3 {
    let mask = settings.contributions;
    let mis = settings.strategy == Strategy::Mis;
    let use_lights = settings.strategy != Strategy::BsdfOnly;
    let use_bsdf_hits = settings.strategy != Strategy::LightOnly;
    let mut l = DVec3::ZERO;
    let mut throughput = DVec3::ONE;
    // The previous vertex: (point, shading normal, BSDF pdf of the current ray).
    let mut previous: Option<(DVec3, DVec3, f64)> = None;
    let mut depth = 0u32;
    loop {
        let Some(hit) = scene.intersect(&ray) else {
            if let Some(sky) = scene.sky() {
                let weight = match previous {
                    None => 1.0,
                    Some(_) if !use_bsdf_hits => 0.0,
                    Some(_) if !mis => 1.0,
                    Some((_, n, bsdf_pdf)) => power_heuristic(bsdf_pdf, scene.sky_pdf(n, ray.dir)),
                };
                if mask.includes(depth) {
                    l += throughput * sky * weight;
                }
            }
            break;
        };

        // Emission reached by this ray.
        let emitted = scene.emitted(hit.shape, hit.normal, -ray.dir);
        if emitted != DVec3::ZERO && mask.includes(depth) {
            let weight = match previous {
                None => 1.0,
                Some(_) if !use_bsdf_hits => 0.0,
                Some(_) if !mis => 1.0,
                Some((p, _, bsdf_pdf)) => power_heuristic(bsdf_pdf, scene.emitter_pdf(p, &hit)),
            };
            l += throughput * emitted * weight;
        }
        if depth >= settings.max_depth {
            break;
        }
        let material = *scene.material(hit.shape);
        if material.is_black() {
            break;
        }
        // Two-sided shading: the normal faces the viewer.
        let n = if hit.normal.dot(ray.dir) < 0.0 {
            hit.normal
        } else {
            -hit.normal
        };
        let frame = Frame::new(n);
        let wo = frame.to_local(-ray.dir);

        // Next-event estimation.
        if use_lights && mask.includes(depth + 1) {
            if let Some(light) = scene.sample_light(hit.point, n, rng) {
                let wi = frame.to_local(light.wi);
                let f = material.eval(wo, wi);
                if f != DVec3::ZERO {
                    let shadow = spawn(hit.point, hit.normal, light.wi);
                    let t_max = if light.distance.is_finite() {
                        (light.distance - epsilon(hit.point)) * (1.0 - 1e-7)
                    } else {
                        f64::INFINITY
                    };
                    if !scene.occluded(&shadow, t_max) {
                        let weight = if light.delta || !mis {
                            1.0
                        } else {
                            power_heuristic(light.pdf, material.pdf(wo, wi))
                        };
                        l += throughput * f * light.radiance * (wi.z * weight / light.pdf);
                    }
                }
            }
        } else if use_lights {
            // Keep the random stream aligned whatever the mask (same paths, other terms).
            rng.next_f64();
            rng.next2();
            rng.next_f64();
        }

        // Continue the path.
        let u = [rng.next_f64(), rng.next_f64(), rng.next_f64()];
        let Some(s) = material.sample(wo, u) else {
            break;
        };
        throughput *= s.f * (s.wi.z / s.pdf);
        let dir = frame.to_world(s.wi);
        previous = Some((hit.point, n, s.pdf));
        ray = spawn(hit.point, hit.normal, dir);
        depth += 1;
        if depth >= settings.roulette_depth {
            let survive = throughput.max_element().clamp(0.05, 1.0);
            if rng.next_f64() >= survive {
                break;
            }
            throughput /= survive;
        }
    }
    l
}
