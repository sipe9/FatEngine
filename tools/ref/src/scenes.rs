//! Built-in scenes: the analytic suite (closed-form answers, reference-validation.md level 1),
//! the Cornell box, and a material sphere row.

use fe_math::glam::DVec3;

use crate::bsdf::Material;
use crate::camera::Camera;
use crate::geometry::Shape;
use crate::scene::{Emission, Scene, SceneBuilder};

/// A scene with its camera and a description.
#[derive(Debug, Clone)]
pub struct Setup {
    pub name: &'static str,
    pub scene: Scene,
    pub camera: Camera,
}

/// Names of the built-in scenes.
pub const NAMES: [&str; 7] = [
    "furnace",
    "sky-plane",
    "point-plane",
    "enclosure",
    "enclosure-walls",
    "cornell",
    "spheres",
];

/// A built-in scene by name.
pub fn by_name(name: &str) -> Option<Setup> {
    Some(match name {
        "furnace" => furnace(Material::Lambert { albedo: DVec3::ONE }, 1.0),
        "sky-plane" => sky_plane(DVec3::splat(0.5), 1.0),
        "point-plane" => point_light_plane(DVec3::splat(0.8), DVec3::splat(10.0), 2.0),
        "enclosure" => enclosure(Some(DVec3::splat(0.5)), 0.0),
        "enclosure-walls" => enclosure(None, 0.5),
        "cornell" => cornell_box(),
        "spheres" => material_spheres(),
        _ => return None,
    })
}

fn look(position: DVec3, target: DVec3, fov_degrees: f64) -> Camera {
    Camera {
        position,
        target,
        up: DVec3::Y,
        fov_y: fov_degrees.to_radians(),
    }
}

/// White furnace: a unit sphere of `material` in a uniform sky of `radiance`. A sphere is
/// convex, so light reflects off it once: a Lambertian of albedo 1 disappears (every pixel
/// equals the sky), albedo ρ gives ρ·L.
pub fn furnace(material: Material, radiance: f64) -> Setup {
    let mut b = SceneBuilder::new();
    b.sphere(DVec3::ZERO, 1.0, material)
        .sky(DVec3::splat(radiance));
    Setup {
        name: "furnace",
        scene: b.build(),
        camera: look(DVec3::new(0.0, 0.0, 4.0), DVec3::ZERO, 40.0),
    }
}

fn floor(b: &mut SceneBuilder, half: f64, material: Material) {
    b.quad(
        [
            DVec3::new(-half, 0.0, half),
            DVec3::new(half, 0.0, half),
            DVec3::new(half, 0.0, -half),
            DVec3::new(-half, 0.0, -half),
        ],
        material,
        None,
    );
}

/// A Lambertian plane under a uniform sky: irradiance `π L`, so outgoing radiance `ρ L`.
pub fn sky_plane(albedo: DVec3, radiance: f64) -> Setup {
    let mut b = SceneBuilder::new();
    floor(&mut b, 100.0, Material::Lambert { albedo });
    b.sky(DVec3::splat(radiance));
    Setup {
        name: "sky-plane",
        scene: b.build(),
        camera: look(DVec3::new(0.0, 1.0, 0.5), DVec3::ZERO, 60.0),
    }
}

/// A Lambertian plane `y = 0` under a point light at height `height`: radiance
/// `ρ/π · I cos θ / d²` (inverse square and cosine).
pub fn point_light_plane(albedo: DVec3, intensity: DVec3, height: f64) -> Setup {
    let mut b = SceneBuilder::new();
    floor(&mut b, 100.0, Material::Lambert { albedo });
    b.point_light(DVec3::new(0.0, height, 0.0), intensity);
    Setup {
        name: "point-plane",
        scene: b.build(),
        camera: look(DVec3::new(0.0, 3.0, 3.0), DVec3::ZERO, 60.0),
    }
}

/// A uniformly emitting sphere (radius 10, radiance `Le` = 1 on both faces, Lambertian walls
/// of `wall_albedo`) around an optional diffuse sphere (radius 1).
///
/// - Inner sphere, black walls: the inner sphere sees `Le` everywhere and reflects `ρ Le`.
/// - No inner sphere, walls of albedo ρw: every wall point sees `L` everywhere, so
///   `L = Le + ρw L`, i.e. `L = Le / (1 − ρw)` (tests deep paths and roulette).
pub fn enclosure(inner: Option<DVec3>, wall_albedo: f64) -> Setup {
    let mut b = SceneBuilder::new();
    let walls = if wall_albedo > 0.0 {
        Material::Lambert {
            albedo: DVec3::splat(wall_albedo),
        }
    } else {
        Material::Black
    };
    b.shape(
        Shape::Sphere {
            center: DVec3::ZERO,
            radius: 10.0,
        },
        walls,
        Some(Emission {
            radiance: DVec3::ONE,
            two_sided: true,
        }),
    );
    if let Some(albedo) = inner {
        b.sphere(DVec3::ZERO, 1.0, Material::Lambert { albedo });
    }
    Setup {
        name: if inner.is_some() {
            "enclosure"
        } else {
            "enclosure-walls"
        },
        scene: b.build(),
        // The inner sphere fills the whole view (corners included).
        camera: look(DVec3::new(0.0, 0.0, 5.0), DVec3::ZERO, 15.0),
    }
}

/// The Cornell box (Cornell University Program of Computer Graphics, measured data), in
/// metres, with the usual RGB approximations of its reflectances and light.
pub fn cornell_box() -> Setup {
    let mm = |x: f64, y: f64, z: f64| DVec3::new(x, y, z) * 0.001;
    let lambert = |r, g, b| Material::Lambert {
        albedo: DVec3::new(r, g, b),
    };
    let white = lambert(0.725, 0.71, 0.68);
    let red = lambert(0.63, 0.065, 0.05);
    let green = lambert(0.14, 0.45, 0.091);
    let mut b = SceneBuilder::new();
    let quad = |q: [[f64; 3]; 4], m: Material, b: &mut SceneBuilder| {
        b.quad(q.map(|[x, y, z]| mm(x, y, z)), m, None);
    };
    // Floor, ceiling, back wall, right (green) and left (red) walls.
    quad(
        [
            [552.8, 0.0, 0.0],
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 559.2],
            [549.6, 0.0, 559.2],
        ],
        white,
        &mut b,
    );
    quad(
        [
            [556.0, 548.8, 0.0],
            [556.0, 548.8, 559.2],
            [0.0, 548.8, 559.2],
            [0.0, 548.8, 0.0],
        ],
        white,
        &mut b,
    );
    quad(
        [
            [549.6, 0.0, 559.2],
            [0.0, 0.0, 559.2],
            [0.0, 548.8, 559.2],
            [556.0, 548.8, 559.2],
        ],
        white,
        &mut b,
    );
    quad(
        [
            [0.0, 0.0, 559.2],
            [0.0, 0.0, 0.0],
            [0.0, 548.8, 0.0],
            [0.0, 548.8, 559.2],
        ],
        green,
        &mut b,
    );
    quad(
        [
            [552.8, 0.0, 0.0],
            [549.6, 0.0, 559.2],
            [556.0, 548.8, 559.2],
            [556.0, 548.8, 0.0],
        ],
        red,
        &mut b,
    );
    // Short block.
    for q in [
        [
            [130.0, 165.0, 65.0],
            [82.0, 165.0, 225.0],
            [240.0, 165.0, 272.0],
            [290.0, 165.0, 114.0],
        ],
        [
            [290.0, 0.0, 114.0],
            [290.0, 165.0, 114.0],
            [240.0, 165.0, 272.0],
            [240.0, 0.0, 272.0],
        ],
        [
            [130.0, 0.0, 65.0],
            [130.0, 165.0, 65.0],
            [290.0, 165.0, 114.0],
            [290.0, 0.0, 114.0],
        ],
        [
            [82.0, 0.0, 225.0],
            [82.0, 165.0, 225.0],
            [130.0, 165.0, 65.0],
            [130.0, 0.0, 65.0],
        ],
        [
            [240.0, 0.0, 272.0],
            [240.0, 165.0, 272.0],
            [82.0, 165.0, 225.0],
            [82.0, 0.0, 225.0],
        ],
    ] {
        quad(q, white, &mut b);
    }
    // Tall block.
    for q in [
        [
            [423.0, 330.0, 247.0],
            [265.0, 330.0, 296.0],
            [314.0, 330.0, 456.0],
            [472.0, 330.0, 406.0],
        ],
        [
            [423.0, 0.0, 247.0],
            [423.0, 330.0, 247.0],
            [472.0, 330.0, 406.0],
            [472.0, 0.0, 406.0],
        ],
        [
            [472.0, 0.0, 406.0],
            [472.0, 330.0, 406.0],
            [314.0, 330.0, 456.0],
            [314.0, 0.0, 456.0],
        ],
        [
            [314.0, 0.0, 456.0],
            [314.0, 330.0, 456.0],
            [265.0, 330.0, 296.0],
            [265.0, 0.0, 296.0],
        ],
        [
            [265.0, 0.0, 296.0],
            [265.0, 330.0, 296.0],
            [423.0, 330.0, 247.0],
            [423.0, 0.0, 247.0],
        ],
    ] {
        quad(q, white, &mut b);
    }
    // The light, just below the ceiling, emitting downwards (counter-clockwise seen from below).
    b.quad(
        [
            mm(343.0, 548.7, 227.0),
            mm(343.0, 548.7, 332.0),
            mm(213.0, 548.7, 332.0),
            mm(213.0, 548.7, 227.0),
        ],
        Material::Lambert {
            albedo: DVec3::splat(0.78),
        },
        Some(Emission {
            radiance: DVec3::new(17.0, 12.0, 4.0),
            two_sided: false,
        }),
    );
    Setup {
        name: "cornell",
        scene: b.build(),
        // 35 mm lens on a 25 mm film: 39.3° vertical field of view.
        camera: look(mm(278.0, 273.0, -800.0), mm(278.0, 273.0, 0.0), 39.307_7),
    }
}

/// A row of standard-material spheres (roughness 0.1 to 1, dielectric above, metal below) on
/// a grey floor, under a sky and a sun.
pub fn material_spheres() -> Setup {
    let mut b = SceneBuilder::new();
    floor(
        &mut b,
        50.0,
        Material::Lambert {
            albedo: DVec3::splat(0.5),
        },
    );
    for i in 0..5 {
        let roughness = 0.1 + 0.225 * f64::from(i);
        let x = -4.4 + 2.2 * f64::from(i);
        for (metallic, z) in [(0.0, -1.2), (1.0, 1.2)] {
            b.sphere(
                DVec3::new(x, 1.0, z),
                1.0,
                Material::Standard {
                    base_color: DVec3::new(0.9, 0.6, 0.3),
                    metallic,
                    roughness,
                },
            );
        }
    }
    b.sky(DVec3::new(0.4, 0.5, 0.7))
        .directional_light(DVec3::new(0.4, 1.0, 0.3), DVec3::splat(3.0));
    Setup {
        name: "spheres",
        scene: b.build(),
        camera: look(DVec3::new(0.0, 5.0, 11.0), DVec3::new(0.0, 0.8, 0.0), 40.0),
    }
}
