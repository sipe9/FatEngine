//! Sky and atmosphere (M6.7, lighting-and-shadows.md): a physically based atmosphere (Hillaire,
//! *A Scalable and Production Ready Sky and Atmosphere Rendering Technique*, EGSR 2020), height
//! fog, and the sun's position from a time of day.
//!
//! **The model:** a planet of radius `bottom_radius` under a shell up to `top_radius` holding
//! Rayleigh scattering (exponential density), Mie scattering and absorption (exponential) and
//! ozone absorption (a tent around `ozone_center`); lengths in kilometres, coefficients per
//! kilometre. [`Atmosphere::default`] is the Earth of the paper.
//!
//! **On the GPU** (`Atmosphere.hlsli`, `AtmosphereLuts.hlsli`): lookup tables in one buffer of
//! `float4` ([`LUT_ELEMENTS`]): transmittance (r, μ) and multiple scattering (r, μ_s), made again
//! when the atmosphere changes; every frame, the sky view (the sky's luminance around the camera),
//! the aerial perspective volume (in-scattering and transmittance along the camera's rays), a
//! prefiltered environment for specular sky lighting and the irradiance for diffuse sky lighting
//! (spherical harmonics). Every table holds luminance for a sun of 1 lux outside the atmosphere;
//! shading multiplies by the sun's illuminance there ([`crate::lighting::Sun`]'s, tinted).
//!
//! **The sun at the ground:** with an atmosphere the sun's illuminance is what reaches the top of
//! the atmosphere; shading lights surfaces with it times the transmittance from the camera
//! towards the sun ([`Atmosphere::sun_transmittance`], computed on the CPU each frame).
//!
//! **The CPU reference** ([`ReferenceSky`]): the same model integrated on the CPU in f64 with
//! finer steps, independent of the GPU tables' parameterizations (the GPU tests compare them).

use std::f64::consts::PI;

use fe_math::Vec3;
use fe_math::glam::DVec3;

/// Transmittance table size (μ across, r down).
pub const TRANSMITTANCE_SIZE: (u32, u32) = (256, 64);
/// Multiple scattering table size (μ_s across, r down).
pub const MULTISCATTER_SIZE: (u32, u32) = (32, 32);
/// Sky view table size (azimuth from the sun across, zenith angle down).
pub const SKY_VIEW_SIZE: (u32, u32) = (192, 108);
/// Aerial perspective volume: screen across and down, depth slices.
pub const AERIAL_SIZE: (u32, u32, u32) = (32, 32, 32);
/// The aerial perspective volume reaches this far, in kilometres (slices quadratic in depth).
pub const AERIAL_KM: f32 = 32.0;
/// The prefiltered environment's finest level (latitude-longitude) and its levels (level `k`
/// for perceptual roughness `k / (levels - 1)`).
pub const ENVIRONMENT_SIZE: (u32, u32) = (64, 32);
pub const ENVIRONMENT_LEVELS: u32 = 6;

/// Element offsets of each table in the lookup table buffer (`float4` elements).
pub const TRANSMITTANCE_BASE: u32 = 0;
pub const MULTISCATTER_BASE: u32 = TRANSMITTANCE_BASE + TRANSMITTANCE_SIZE.0 * TRANSMITTANCE_SIZE.1;
pub const SKY_VIEW_BASE: u32 = MULTISCATTER_BASE + MULTISCATTER_SIZE.0 * MULTISCATTER_SIZE.1;
pub const AERIAL_BASE: u32 = SKY_VIEW_BASE + SKY_VIEW_SIZE.0 * SKY_VIEW_SIZE.1;
pub const ENVIRONMENT_BASE: u32 = AERIAL_BASE + AERIAL_SIZE.0 * AERIAL_SIZE.1 * AERIAL_SIZE.2;
/// Nine `float4`: the irradiance's spherical harmonics (bands 0–2, already convolved with the
/// cosine lobe: `E(n) = Σ c Y(n)`).
pub const IRRADIANCE_BASE: u32 = ENVIRONMENT_BASE + environment_elements();
/// Elements of the whole buffer.
pub const LUT_ELEMENTS: u32 = IRRADIANCE_BASE + 9;

/// `float4` elements of every environment level together.
pub const fn environment_elements() -> u32 {
    let mut total = 0;
    let mut k = 0;
    while k < ENVIRONMENT_LEVELS {
        total += (ENVIRONMENT_SIZE.0 >> k) * (ENVIRONMENT_SIZE.1 >> k);
        k += 1;
    }
    total
}

/// A planet's atmosphere (lengths in km, coefficients per km).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Atmosphere {
    /// The ground's radius.
    pub bottom_radius: f32,
    /// The atmosphere's outer radius.
    pub top_radius: f32,
    /// Rayleigh scattering at the ground (rgb) and its density's scale height.
    pub rayleigh_scattering: [f32; 3],
    pub rayleigh_scale_height: f32,
    /// Mie scattering and absorption at the ground, their scale height and the phase function's
    /// anisotropy (Cornette-Shanks).
    pub mie_scattering: f32,
    pub mie_absorption: f32,
    pub mie_scale_height: f32,
    pub mie_anisotropy: f32,
    /// Ozone absorption at its peak (rgb), the peak's altitude and the tent's full width.
    pub ozone_absorption: [f32; 3],
    pub ozone_center: f32,
    pub ozone_width: f32,
    /// The ground's albedo (light it reflects into the atmosphere and the sky below the
    /// horizon).
    pub ground_albedo: [f32; 3],
    /// Altitude of the world's origin (y = 0) above the ground, in metres.
    pub origin_altitude: f32,
}

impl Default for Atmosphere {
    /// The Earth (Hillaire 2020).
    fn default() -> Atmosphere {
        Atmosphere {
            bottom_radius: 6360.0,
            top_radius: 6460.0,
            rayleigh_scattering: [5.802e-3, 13.558e-3, 33.1e-3],
            rayleigh_scale_height: 8.0,
            mie_scattering: 3.996e-3,
            mie_absorption: 4.40e-3,
            mie_scale_height: 1.2,
            mie_anisotropy: 0.8,
            ozone_absorption: [0.650e-3, 1.881e-3, 0.085e-3],
            ozone_center: 25.0,
            ozone_width: 30.0,
            ground_albedo: [0.3; 3],
            origin_altitude: 0.0,
        }
    }
}

/// The sun's illuminance outside the atmosphere in lux (about the real sun's): maps with an
/// atmosphere and no `sun_lux` get it.
pub const SOLAR_ILLUMINANCE: f32 = 128_000.0;

/// Lowest altitude the camera is taken to be at, in km (on the ground, the sky view's horizon
/// is undefined).
pub const MIN_CAMERA_ALTITUDE_KM: f64 = 0.001;

impl Atmosphere {
    /// What the transmittance and multiple scattering tables depend on (everything but where
    /// the world sits), as bits: another key means the tables are made again.
    pub fn table_key(&self) -> Vec<u32> {
        let mut key = vec![
            self.bottom_radius,
            self.top_radius,
            self.rayleigh_scale_height,
            self.mie_scattering,
            self.mie_absorption,
            self.mie_scale_height,
            self.mie_anisotropy,
            self.ozone_center,
            self.ozone_width,
        ];
        key.extend(self.rayleigh_scattering);
        key.extend(self.ozone_absorption);
        key.extend(self.ground_albedo);
        key.into_iter().map(f32::to_bits).collect()
    }

    /// Whether the values make an atmosphere the tables can hold: radii `0 < bottom < top`,
    /// coefficients and heights finite and not negative (scale heights more than 0), anisotropy
    /// in (−1, 1), albedo in [0, 1].
    pub fn is_valid(&self) -> bool {
        let finite_non_negative = |v: f32| v.is_finite() && v >= 0.0;
        self.bottom_radius > 0.0
            && self.top_radius > self.bottom_radius
            && self.top_radius.is_finite()
            && self
                .rayleigh_scattering
                .iter()
                .all(|v| finite_non_negative(*v))
            && self.rayleigh_scale_height > 0.0
            && finite_non_negative(self.mie_scattering)
            && finite_non_negative(self.mie_absorption)
            && self.mie_scale_height > 0.0
            && self.mie_anisotropy.abs() < 1.0
            && self
                .ozone_absorption
                .iter()
                .all(|v| finite_non_negative(*v))
            && finite_non_negative(self.ozone_center)
            && self.ozone_width > 0.0
            && self
                .ground_albedo
                .iter()
                .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            && self.origin_altitude.is_finite()
    }

    /// Where a world position (metres) is relative to the planet's centre, in km: the planet's
    /// up is +Y, the world's origin `origin_altitude` above the ground. At least
    /// [`MIN_CAMERA_ALTITUDE_KM`] above the ground, and inside the atmosphere.
    pub fn planet_position(&self, world: Vec3) -> DVec3 {
        let p = DVec3::new(
            f64::from(world.x) * 1e-3,
            f64::from(self.bottom_radius)
                + (f64::from(world.y) + f64::from(self.origin_altitude)) * 1e-3,
            f64::from(world.z) * 1e-3,
        );
        let r = p.length();
        let bottom = f64::from(self.bottom_radius) + MIN_CAMERA_ALTITUDE_KM;
        let top = f64::from(self.top_radius) - 1e-3;
        p * (r.clamp(bottom, top) / r.max(1e-9))
    }

    /// Medium at altitude `h` km: Rayleigh scattering, Mie scattering, extinction.
    fn medium(&self, h: f64) -> (DVec3, f64, DVec3) {
        let h = h.max(0.0);
        let rayleigh_density = (-h / f64::from(self.rayleigh_scale_height)).exp();
        let mie_density = (-h / f64::from(self.mie_scale_height)).exp();
        let half = f64::from(self.ozone_width) * 0.5;
        let ozone_density = (1.0 - (h - f64::from(self.ozone_center)).abs() / half).max(0.0);
        let rayleigh = dvec3(self.rayleigh_scattering) * rayleigh_density;
        let mie = f64::from(self.mie_scattering) * mie_density;
        let extinction = rayleigh
            + DVec3::splat(
                (f64::from(self.mie_scattering) + f64::from(self.mie_absorption)) * mie_density,
            )
            + dvec3(self.ozone_absorption) * ozone_density;
        (rayleigh, mie, extinction)
    }

    /// Transmittance from `p` (km from the planet's centre) along `d` to the top of the
    /// atmosphere (zero if the ray meets the ground), integrated in `steps` midpoint steps.
    pub fn transmittance_along(&self, p: DVec3, d: DVec3, steps: u32) -> DVec3 {
        if ray_sphere(p, d, f64::from(self.bottom_radius)).is_some() {
            return DVec3::ZERO;
        }
        let Some(t_max) = ray_sphere(p, d, f64::from(self.top_radius)) else {
            return DVec3::ONE;
        };
        let dt = t_max / f64::from(steps);
        let mut depth = DVec3::ZERO;
        for i in 0..steps {
            let q = p + d * ((f64::from(i) + 0.5) * dt);
            depth += self.medium(q.length() - f64::from(self.bottom_radius)).2 * dt;
        }
        (-depth).exp()
    }

    /// The transmittance from a world position (metres) towards the sun (`sun`: the direction
    /// towards it): what of the sun's illuminance outside the atmosphere reaches there.
    pub fn sun_transmittance(&self, world: Vec3, sun: Vec3) -> [f32; 3] {
        let d = sun.as_dvec3().normalize_or_zero();
        if d == DVec3::ZERO {
            return [0.0; 3];
        }
        let t = self.transmittance_along(self.planet_position(world), d, 128);
        [t.x as f32, t.y as f32, t.z as f32]
    }
}

fn dvec3(v: [f32; 3]) -> DVec3 {
    DVec3::new(f64::from(v[0]), f64::from(v[1]), f64::from(v[2]))
}

/// The nearest distance along `d` (unit) from `p` where the ray meets a sphere of `radius`
/// around the origin, if ahead.
fn ray_sphere(p: DVec3, d: DVec3, radius: f64) -> Option<f64> {
    let b = p.dot(d);
    let c = p.length_squared() - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let s = disc.sqrt();
    let (t0, t1) = (-b - s, -b + s);
    if t0 >= 0.0 {
        Some(t0)
    } else if t1 >= 0.0 {
        Some(t1)
    } else {
        None
    }
}

/// Rayleigh's phase function.
fn rayleigh_phase(c: f64) -> f64 {
    3.0 / (16.0 * PI) * (1.0 + c * c)
}

/// The Cornette-Shanks phase function (Mie).
fn mie_phase(g: f64, c: f64) -> f64 {
    let k = 3.0 / (8.0 * PI) * (1.0 - g * g) / (2.0 + g * g);
    k * (1.0 + c * c) / (1.0 + g * g - 2.0 * g * c).powf(1.5)
}

/// The Henyey-Greenstein phase function (height fog).
pub fn henyey_greenstein(g: f32, c: f32) -> f32 {
    let d = 1.0 + g * g - 2.0 * g * c;
    (1.0 - g * g) / (4.0 * std::f32::consts::PI * d * d.sqrt())
}

/// The sky of an [`Atmosphere`] integrated on the CPU (f64): a reference for the GPU tables.
/// Multiple scattering uses Hillaire's isotropic approximation (Ψ_ms), tabulated here like the
/// GPU's but from exactly integrated transmittance.
#[derive(Debug, Clone)]
pub struct ReferenceSky {
    atmosphere: Atmosphere,
    /// Ψ_ms over (μ_s, altitude), [`MULTISCATTER_SIZE`].
    multiscatter: Vec<DVec3>,
}

impl ReferenceSky {
    pub fn new(atmosphere: Atmosphere) -> ReferenceSky {
        let (w, h) = MULTISCATTER_SIZE;
        let mut multiscatter = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let mu_s = f64::from(x) / f64::from(w - 1) * 2.0 - 1.0;
                let altitude = f64::from(y) / f64::from(h - 1);
                multiscatter.push(ms_entry(&atmosphere, mu_s, altitude));
            }
        }
        ReferenceSky {
            atmosphere,
            multiscatter,
        }
    }

    /// Ψ_ms at radius `r` km and sun cosine `mu_s` (bilinear in the table).
    pub fn multiscatter(&self, r: f64, mu_s: f64) -> DVec3 {
        let a = &self.atmosphere;
        let (w, h) = MULTISCATTER_SIZE;
        let u = ((mu_s * 0.5 + 0.5).clamp(0.0, 1.0)) * f64::from(w - 1);
        let v = ((r - f64::from(a.bottom_radius)) / f64::from(a.top_radius - a.bottom_radius))
            .clamp(0.0, 1.0)
            * f64::from(h - 1);
        let (x0, y0) = ((u as u32).min(w - 2), (v as u32).min(h - 2));
        let (fx, fy) = (u - f64::from(x0), v - f64::from(y0));
        let at = |x: u32, y: u32| self.multiscatter[(y * w + x) as usize];
        let top = at(x0, y0).lerp(at(x0 + 1, y0), fx);
        let bottom = at(x0, y0 + 1).lerp(at(x0 + 1, y0 + 1), fx);
        top.lerp(bottom, fy)
    }

    /// The sky's luminance seen from world position `world` (metres) along `dir`, for a sun of
    /// 1 lux outside the atmosphere towards `sun`, ground included below the horizon (the sun's
    /// disc not included): `steps` steps along the ray.
    pub fn luminance(&self, world: Vec3, dir: Vec3, sun: Vec3, steps: u32) -> DVec3 {
        let p = self.atmosphere.planet_position(world);
        self.integrate(
            p,
            dir.as_dvec3().normalize(),
            sun.as_dvec3().normalize(),
            steps,
        )
    }

    fn integrate(&self, p: DVec3, d: DVec3, sun: DVec3, steps: u32) -> DVec3 {
        let a = &self.atmosphere;
        let bottom = f64::from(a.bottom_radius);
        let ground = ray_sphere(p, d, bottom);
        let Some(t_max) = ground.or_else(|| ray_sphere(p, d, f64::from(a.top_radius))) else {
            return DVec3::ZERO;
        };
        let c = d.dot(sun);
        let (pr, pm) = (rayleigh_phase(c), mie_phase(f64::from(a.mie_anisotropy), c));
        let dt = t_max / f64::from(steps);
        let mut throughput = DVec3::ONE;
        let mut l = DVec3::ZERO;
        for i in 0..steps {
            let q = p + d * ((f64::from(i) + 0.5) * dt);
            let r = q.length();
            let up = q / r;
            let (rayleigh, mie, extinction) = a.medium(r - bottom);
            let sun_t = a.transmittance_along(q, sun, 64);
            let scattering = rayleigh + DVec3::splat(mie);
            let s = sun_t * (rayleigh * pr + DVec3::splat(mie * pm))
                + self.multiscatter(r, up.dot(sun)) * scattering;
            let sample_t = (-extinction * dt).exp();
            l += throughput * s * (DVec3::ONE - sample_t) / extinction.max(DVec3::splat(1e-12));
            throughput *= sample_t;
        }
        if ground.is_some() {
            let q = p + d * t_max;
            let up = q.normalize();
            let mu_s = up.dot(sun);
            let sun_t = a.transmittance_along(q + up * 1e-6, sun, 64);
            l += throughput * sun_t * mu_s.max(0.0) * dvec3(a.ground_albedo) / PI;
        }
        l
    }
}

/// Ψ_ms (Hillaire 2020, §5.5) at sun cosine `mu_s` and relative altitude `altitude` (0 the
/// ground, 1 the top): second-order isotropic scattering over 64 directions, divided by
/// `1 − f_ms`.
fn ms_entry(a: &Atmosphere, mu_s: f64, altitude: f64) -> DVec3 {
    let bottom = f64::from(a.bottom_radius);
    let top = f64::from(a.top_radius);
    let r = (bottom + altitude * (top - bottom)).clamp(bottom + 1e-4, top - 1e-4);
    let p = DVec3::new(0.0, r, 0.0);
    let sun = DVec3::new((1.0 - mu_s * mu_s).max(0.0).sqrt(), mu_s, 0.0);
    let mut l_sum = DVec3::ZERO;
    let mut f_sum = DVec3::ZERO;
    let isotropic = 1.0 / (4.0 * PI);
    for i in 0..64u32 {
        let d = sphere_direction(i);
        let ground = ray_sphere(p, d, bottom);
        let Some(t_max) = ground.or_else(|| ray_sphere(p, d, top)) else {
            continue;
        };
        let steps = 20u32;
        let dt = t_max / f64::from(steps);
        let mut throughput = DVec3::ONE;
        for s in 0..steps {
            let q = p + d * ((f64::from(s) + 0.5) * dt);
            let (rayleigh, mie, extinction) = a.medium(q.length() - bottom);
            let scattering = rayleigh + DVec3::splat(mie);
            let sun_t = a.transmittance_along(q, sun, 24);
            let sample_t = (-extinction * dt).exp();
            let integral = (DVec3::ONE - sample_t) / extinction.max(DVec3::splat(1e-12));
            l_sum += throughput * sun_t * scattering * isotropic * integral;
            f_sum += throughput * scattering * integral;
            throughput *= sample_t;
        }
        if ground.is_some() {
            let q = p + d * t_max;
            let up = q.normalize();
            let sun_t = a.transmittance_along(q + up * 1e-6, sun, 24);
            l_sum += throughput * sun_t * up.dot(sun).max(0.0) * dvec3(a.ground_albedo) / PI;
        }
    }
    // Averages over the sphere (the isotropic phase times the sphere's solid angle is 1).
    let l2 = l_sum / 64.0;
    let f = f_sum / 64.0;
    l2 / (DVec3::ONE - f)
}

/// Direction `i` of 64 over the sphere (8 × 8 cells uniform in z and azimuth), as the GPU's.
fn sphere_direction(i: u32) -> DVec3 {
    let u = (f64::from(i % 8) + 0.5) / 8.0;
    let v = (f64::from(i / 8) + 0.5) / 8.0;
    let cos_theta = 1.0 - 2.0 * v;
    let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
    let phi = 2.0 * PI * u;
    DVec3::new(sin_theta * phi.cos(), cos_theta, sin_theta * phi.sin())
}

/// Exponential height fog: extinction `density` per metre at world height `height`, changing by
/// `exp(−falloff · Δh)` with height, scattering the sky's light (its average) and the sun's
/// (Henyey-Greenstein with `anisotropy`) with `albedo`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeightFog {
    pub density: f32,
    pub height: f32,
    pub falloff: f32,
    pub albedo: [f32; 3],
    pub anisotropy: f32,
}

impl Default for HeightFog {
    fn default() -> HeightFog {
        HeightFog {
            density: 0.002,
            height: 0.0,
            falloff: 0.05,
            albedo: [1.0; 3],
            anisotropy: 0.6,
        }
    }
}

impl HeightFog {
    /// Whether the values are usable: density and falloff finite and not negative, height
    /// finite, albedo in [0, 1], anisotropy in (−1, 1).
    pub fn is_valid(&self) -> bool {
        self.density.is_finite()
            && self.density >= 0.0
            && self.falloff.is_finite()
            && self.falloff >= 0.0
            && self.height.is_finite()
            && self
                .albedo
                .iter()
                .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            && self.anisotropy.abs() < 1.0
    }

    /// The fog's transmittance between world positions `from` and `to` (the shader's formula).
    pub fn transmittance(&self, from: Vec3, to: Vec3) -> f32 {
        let d = to - from;
        let distance = d.length();
        let dy = d.y;
        let base = self.density * (-self.falloff * (from.y - self.height)).exp();
        let k = self.falloff * dy;
        let shape = if k.abs() > 1e-4 {
            (1.0 - (-k).exp()) / k
        } else {
            1.0
        };
        (-base * distance * shape).exp()
    }
}

/// The sun's position from a time of day: `latitude` in degrees (north positive), the day of the
/// year (1 = 1 January), the local solar `hour` (12: the sun due south in the northern
/// hemisphere, highest), and `north`, the world heading of north in degrees from −Z towards +X
/// (0: north is −Z and east +X, with +Y up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeOfDay {
    pub latitude: f32,
    pub day_of_year: f32,
    pub hour: f32,
    pub north: f32,
}

impl TimeOfDay {
    /// The direction towards the sun (unit, world space), below the horizon at night.
    pub fn sun_direction(&self) -> Vec3 {
        let (elevation, azimuth) = self.sun_angles();
        // Azimuth from north towards east; north is −Z turned by `north` towards +X.
        let heading = azimuth + f64::from(self.north).to_radians();
        let horizontal = elevation.cos();
        Vec3::new(
            (horizontal * heading.sin()) as f32,
            elevation.sin() as f32,
            (-horizontal * heading.cos()) as f32,
        )
    }

    /// The sun's elevation above the horizon and its azimuth from north towards east, in
    /// radians (declination from the day, hour angle from the solar time; no equation of time).
    pub fn sun_angles(&self) -> (f64, f64) {
        let latitude = f64::from(self.latitude).to_radians();
        let declination = 23.44f64.to_radians()
            * (2.0 * PI * (284.0 + f64::from(self.day_of_year)) / 365.0).sin();
        let hour_angle = (15.0 * (f64::from(self.hour) - 12.0)).to_radians();
        let sin_elevation = latitude.sin() * declination.sin()
            + latitude.cos() * declination.cos() * hour_angle.cos();
        let elevation = sin_elevation.clamp(-1.0, 1.0).asin();
        // Azimuth from north towards east.
        let y = -hour_angle.sin() * declination.cos();
        let x = declination.sin() * latitude.cos()
            - declination.cos() * latitude.sin() * hour_angle.cos();
        let azimuth = y.atan2(x).rem_euclid(2.0 * PI);
        (elevation, azimuth)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_layout_is_packed() {
        assert_eq!(environment_elements(), 2048 + 512 + 128 + 32 + 8 + 2);
        assert_eq!(MULTISCATTER_BASE, 16_384);
        assert_eq!(IRRADIANCE_BASE + 9, LUT_ELEMENTS);
    }

    #[test]
    fn time_of_day_puts_the_sun_where_it_belongs() {
        // Equinox at the equator: overhead at noon, rising in the east, setting in the west.
        let equinox = |hour| TimeOfDay {
            latitude: 0.0,
            day_of_year: 80.0,
            hour,
            north: 0.0,
        };
        let noon = equinox(12.0).sun_direction();
        assert!(noon.y > 0.999, "{noon}");
        let morning = equinox(6.5).sun_direction();
        assert!(morning.x > 0.95 && morning.y > 0.0, "east is +X: {morning}");
        let evening = equinox(17.5).sun_direction();
        assert!(evening.x < -0.95 && evening.y > 0.0, "{evening}");
        assert!(equinox(0.0).sun_direction().y < -0.99, "night");
        // 60° north in midsummer: due south at noon, 53.4° up; midnight sun barely below.
        let summer = TimeOfDay {
            latitude: 60.0,
            day_of_year: 172.0,
            hour: 12.0,
            north: 0.0,
        };
        let d = summer.sun_direction();
        assert!((d.y.asin().to_degrees() - 53.44).abs() < 0.1, "{d}");
        assert!(d.z > 0.0 && d.x.abs() < 1e-4, "south is +Z: {d}");
        let midnight = TimeOfDay {
            hour: 0.0,
            ..summer
        }
        .sun_direction();
        assert!(
            (midnight.y.asin().to_degrees() + 6.56).abs() < 0.1,
            "{midnight}"
        );
        // Turning north turns the sun with it.
        let turned = TimeOfDay {
            north: 90.0,
            ..summer
        }
        .sun_direction();
        assert!(turned.x < -0.5 && turned.z.abs() < 1e-4, "{turned}");
    }

    #[test]
    fn transmittance_follows_the_air_mass() {
        let a = Atmosphere::default();
        let up = a.sun_transmittance(Vec3::ZERO, Vec3::Y);
        // Straight up from sea level, blue is scattered most; red keeps about 96%.
        assert!(
            up[0] > 0.9 && up[0] < 0.98 && up[2] < up[1] && up[1] < up[0],
            "{up:?}"
        );
        let low = a.sun_transmittance(Vec3::ZERO, Vec3::new(1.0, 0.1, 0.0));
        assert!(
            low[2] < up[2] * 0.5,
            "a low sun is redder and dimmer: {low:?}"
        );
        assert_eq!(
            a.sun_transmittance(Vec3::ZERO, Vec3::new(1.0, -0.1, 0.0)),
            [0.0; 3],
            "below the horizon"
        );
        // Higher up there is less air above.
        let high = a.sun_transmittance(Vec3::new(0.0, 5000.0, 0.0), Vec3::Y);
        assert!(high[2] > up[2]);
    }

    #[test]
    fn the_reference_sky_is_blue_and_dark_at_night() {
        let sky = ReferenceSky::new(Atmosphere::default());
        let sun = Vec3::new(0.0, 0.7, -0.7).normalize();
        let zenith = sky.luminance(Vec3::ZERO, Vec3::Y, sun, 32);
        assert!(zenith.z > zenith.y && zenith.y > zenith.x, "blue: {zenith}");
        // A clear zenith under a sun 45° up is a few thousand nits per 100,000 lux.
        assert!(zenith.y > 0.01 && zenith.y < 0.2, "{zenith}");
        let night = sky.luminance(Vec3::ZERO, Vec3::Y, -sun, 32);
        assert!(night.y < zenith.y * 0.05, "{night}");
        // The ground below the horizon reflects the sun.
        let ground = sky.luminance(Vec3::new(0.0, 100.0, 0.0), -Vec3::Y, sun, 32);
        assert!(ground.x > 0.01, "{ground}");
    }

    #[test]
    fn height_fog_thins_with_height() {
        let fog = HeightFog {
            density: 0.01,
            height: 0.0,
            falloff: 0.1,
            ..HeightFog::default()
        };
        let level = fog.transmittance(Vec3::ZERO, Vec3::new(100.0, 0.0, 0.0));
        assert!((level - (-1.0f32).exp()).abs() < 1e-5, "{level}");
        let up = fog.transmittance(Vec3::ZERO, Vec3::new(0.0, 100.0, 0.0));
        // ∫ 0.01 e^{-0.1 y} dy over 0..100 = 0.1 (1 − e^{-10}).
        assert!(
            (up - (-0.1f32 * (1.0 - (-10.0f32).exp())).exp()).abs() < 1e-4,
            "{up}"
        );
        assert!(up > level);
    }
}
