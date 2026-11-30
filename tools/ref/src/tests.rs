//! The analytic suite (reference-validation.md, level 1) and the path tracer's consistency
//! checks: every scene here has a known answer, or two ways of computing the same answer.

use std::f64::consts::PI;

use fe_math::glam::DVec3;

use super::*;
use crate::scenes::{
    cornell_box, enclosure, furnace, material_spheres, point_light_plane, sky_plane,
};

fn settings(size: u32, samples: u32) -> RenderSettings {
    RenderSettings {
        width: size,
        height: size,
        samples,
        filter: PixelFilter::Center,
        ..RenderSettings::default()
    }
}

/// `|a - b| <= k σ + tolerance` per channel.
fn assert_close(what: &str, value: DVec3, expected: DVec3, sigma: DVec3, tolerance: f64) {
    let err = (value - expected).abs();
    let bound = sigma * 5.0 + DVec3::splat(tolerance);
    assert!(
        err.cmple(bound).all(),
        "{what}: {value} vs expected {expected} (σ {sigma}, tolerance {tolerance})"
    );
}

#[test]
fn white_furnace_hides_a_perfect_diffuser() {
    let setup = furnace(Material::Lambert { albedo: DVec3::ONE }, 1.0);
    let image = render(&setup.scene, &setup.camera, &settings(16, 8));
    assert_eq!(image.invalid_samples, 0);
    // Zero variance here: light and BSDF sampling are both cosine-distributed.
    for (i, p) in image.mean.iter().enumerate() {
        assert_close(&format!("pixel {i}"), *p, DVec3::ONE, DVec3::ZERO, 1e-12);
    }
}

#[test]
fn furnace_scales_with_albedo() {
    let albedo = DVec3::new(0.25, 0.5, 0.75);
    let setup = furnace(Material::Lambert { albedo }, 2.0);
    let image = render(&setup.scene, &setup.camera, &settings(16, 4));
    // The center sees the sphere, the corner the sky.
    assert_close(
        "sphere",
        image.pixel(8, 8),
        albedo * 2.0,
        DVec3::ZERO,
        1e-12,
    );
    assert_close(
        "sky",
        image.pixel(0, 0),
        DVec3::splat(2.0),
        DVec3::ZERO,
        1e-12,
    );
}

#[test]
fn uniform_sky_over_a_diffuse_plane() {
    // Irradiance π L: outgoing radiance ρ L.
    let setup = sky_plane(DVec3::splat(0.3), 1.5);
    let image = render(&setup.scene, &setup.camera, &settings(12, 4));
    for p in &image.mean {
        assert_close("plane", *p, DVec3::splat(0.45), DVec3::ZERO, 1e-12);
    }
    assert!((scene::sky_irradiance(1.5) - 1.5 * PI).abs() < 1e-15);
}

#[test]
fn point_light_follows_inverse_square_and_cosine() {
    let (albedo, intensity, height) = (DVec3::splat(0.8), DVec3::new(10.0, 5.0, 2.5), 2.0);
    let setup = point_light_plane(albedo, intensity, height);
    let s = settings(16, 2);
    let image = render(&setup.scene, &setup.camera, &s);
    let frame = setup.camera.frame(s.width, s.height);
    let light = DVec3::new(0.0, height, 0.0);
    for y in 0..s.height {
        for x in 0..s.width {
            let ray = frame.ray(f64::from(x) + 0.5, f64::from(y) + 0.5);
            let t = -ray.origin.y / ray.dir.y;
            let expected = if t > 0.0 {
                let q = ray.at(t);
                let to = light - q;
                let d2 = to.length_squared();
                let cos = to.y / d2.sqrt();
                albedo / PI * intensity * cos / d2
            } else {
                DVec3::ZERO
            };
            let value = image.pixel(x, y);
            assert_close(
                &format!("({x}, {y})"),
                value,
                expected,
                DVec3::ZERO,
                1e-12 * expected.max_element().max(1.0),
            );
        }
    }
}

#[test]
fn diffuse_sphere_inside_an_emitting_sphere() {
    // Black walls emitting 1: the inner sphere reflects ρ · 1. Light comes only through
    // sampling the enclosing sphere from inside (area sampling) and BSDF hits, with MIS.
    let setup = enclosure(Some(DVec3::splat(0.5)), 0.0);
    let image = render(&setup.scene, &setup.camera, &settings(8, 256));
    let (mean, sigma) = image.average();
    assert_close("inner sphere", mean, DVec3::splat(0.5), sigma, 1e-9);
}

#[test]
fn reflective_enclosure_converges_to_the_geometric_series() {
    // L = Le + ρ L → L = Le / (1 − ρ) = 2: deep paths and Russian roulette, unbiased.
    let setup = enclosure(None, 0.5);
    let mut s = settings(8, 512);
    s.max_depth = 64;
    let image = render(&setup.scene, &setup.camera, &s);
    let (mean, sigma) = image.average();
    assert_close("walls", mean, DVec3::splat(2.0), sigma, 1e-9);
    assert!(
        sigma.max_element() < 0.02,
        "too noisy to mean anything: {sigma}"
    );
}

#[test]
fn strategies_agree_on_the_cornell_box() {
    let setup = cornell_box();
    let mut s = settings(24, 96);
    s.filter = PixelFilter::Box;
    let results: Vec<(Strategy, DVec3, DVec3)> =
        [Strategy::Mis, Strategy::LightOnly, Strategy::BsdfOnly]
            .into_iter()
            .map(|strategy| {
                let image = render(
                    &setup.scene,
                    &setup.camera,
                    &RenderSettings { strategy, ..s },
                );
                assert_eq!(image.invalid_samples, 0);
                let (mean, sigma) = image.average();
                (strategy, mean, sigma)
            })
            .collect();
    let (_, reference, ref_sigma) = results[0];
    for (strategy, mean, sigma) in &results[1..] {
        let combined = (ref_sigma * ref_sigma + *sigma * *sigma).map(f64::sqrt);
        assert_close(
            &format!("{strategy:?} vs MIS"),
            *mean,
            reference,
            combined,
            1e-9,
        );
    }
    // MIS is the least noisy of the three.
    assert!(results[0].2.max_element() <= results[2].2.max_element());
}

#[test]
fn cornell_box_light_and_walls() {
    let setup = cornell_box();
    let mut s = settings(32, 16);
    s.contributions = Contributions {
        emitted: true,
        direct: false,
        indirect: false,
    };
    let emitted = render(&setup.scene, &setup.camera, &s);
    // Pixels that see the light see exactly its radiance; nothing else emits.
    let light = DVec3::new(17.0, 12.0, 4.0);
    let lit = emitted.mean.iter().filter(|p| **p == light).count();
    assert!(lit > 0, "the light is in view");
    assert!(
        emitted
            .mean
            .iter()
            .all(|p| *p == light || *p == DVec3::ZERO)
    );
    // With all terms: the left wall is red, the right wall green.
    s.contributions = Contributions::ALL;
    s.samples = 64;
    let image = render(&setup.scene, &setup.camera, &s);
    let left = image.pixel(1, 16);
    let right = image.pixel(30, 16);
    assert!(left.x > 2.0 * left.y, "left wall {left}");
    assert!(right.y > 2.0 * right.x, "right wall {right}");
}

#[test]
fn contribution_terms_add_up_to_the_whole() {
    let setup = cornell_box();
    let base = settings(12, 16);
    let only = |emitted, direct, indirect| {
        render(
            &setup.scene,
            &setup.camera,
            &RenderSettings {
                contributions: Contributions {
                    emitted,
                    direct,
                    indirect,
                },
                ..base
            },
        )
    };
    let all = render(&setup.scene, &setup.camera, &base);
    let parts = [
        only(true, false, false),
        only(false, true, false),
        only(false, false, true),
    ];
    for i in 0..all.mean.len() {
        let sum: DVec3 = parts.iter().map(|p| p.mean[i]).sum();
        assert!(
            (sum - all.mean[i]).abs().max_element() <= 1e-9 * (1.0 + all.mean[i].max_element())
        );
    }
}

#[test]
fn renders_are_deterministic_for_any_thread_count() {
    let setup = material_spheres();
    let s = RenderSettings {
        filter: PixelFilter::Box,
        ..settings(20, 8)
    };
    let one = render(
        &setup.scene,
        &setup.camera,
        &RenderSettings { threads: 1, ..s },
    );
    let many = render(
        &setup.scene,
        &setup.camera,
        &RenderSettings { threads: 3, ..s },
    );
    assert_eq!(one, many);
    assert_eq!(one.invalid_samples, 0);
    let other_seed = render(
        &setup.scene,
        &setup.camera,
        &RenderSettings { seed: 2, ..s },
    );
    assert_ne!(one.mean, other_seed.mean);
}

#[test]
fn exr_output_round_trips() {
    let setup = cornell_box();
    let image = render(&setup.scene, &setup.camera, &settings(8, 4));
    let dir = tempfile::tempdir().expect("tempdir");
    let mean = dir.path().join("cornell.exr");
    let var = dir.path().join("cornell_var.exr");
    image.save_exr(&mean).expect("save");
    image.save_variance_exr(&var).expect("save variance");
    let back = fe_platform::exr::load(&mean).expect("load");
    assert_eq!((back.width, back.height), (8, 8));
    // EXR files list channels alphabetically: look them up by name.
    let channel = |img: &fe_platform::exr::ImageF32, name: &str| {
        img.channels
            .iter()
            .position(|c| c == name)
            .expect("channel")
    };
    let (r, a) = (channel(&back, "R"), channel(&back, "A"));
    for (i, p) in image.mean.iter().enumerate() {
        let (x, y) = (i as u32 % 8, i as u32 / 8);
        assert_eq!(back.get(x, y, r), p.x as f32);
        assert_eq!(back.get(x, y, a), 1.0);
    }
    let var_back = fe_platform::exr::load(&var).expect("load variance");
    let g = channel(&var_back, "G");
    assert_eq!(var_back.get(0, 0, g), image.variance[0].y as f32);
}
