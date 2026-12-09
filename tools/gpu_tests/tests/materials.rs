//! Scene materials (TESTING.md → Renderer, M3.4): loaded meshes draw through the indexed path
//! with their own materials; sRGB base color textures, BC4 occlusion and BC5 normal maps are
//! sampled as authored, and the normal-map convention (green up, texture coordinates from the
//! top left, MikkTSpace tangents) tilts normals the right way. WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::rt::{capture, rt_presenter, run, scene_reference};
use common::{assert_clean, device, presenter, scene_library, visibility_library};
use fe_asset::Guid;
use fe_asset::material::{ShadingModel, TextureSlot};
use fe_asset::texture::{PixelFormat, TextureAsset};
use fe_gpu_types::GpuType;
use fe_math::{Affine3A, Camera, Sphere, Vec3};
use fe_platform::DrawList;
use fe_render::mesh::{
    MaterialData, MaterialId, MaterialParam, MeshData, MeshId, Submesh, TextureId,
};
use fe_render::scene::{InstanceDesc, Scene};
use fe_render::scene_gpu::{DebugView, ScenePath, SceneReference};
use fe_render::types::SceneVertex;
use fe_render::{GpuPresenter, PresentTarget};

const SIZE: (u32, u32) = (64, 64);

/// A 2 m quad in the XY plane facing +Z, texture coordinates from the top left (v = 0 at the
/// top, y = +1), with the tangent MikkTSpace gives that layout (+X, sign −1).
fn quad(material: MaterialId) -> MeshData {
    let corner = |x: f32, y: f32| SceneVertex {
        position: [x, y, 0.0],
        normal: [0.0, 0.0, 1.0],
        tangent: [1.0, 0.0, 0.0, -1.0],
        uv: [(x + 1.0) * 0.5, (1.0 - y) * 0.5],
    };
    MeshData {
        name: "quad".into(),
        vertices: vec![
            corner(-1.0, -1.0),
            corner(1.0, -1.0),
            corner(1.0, 1.0),
            corner(-1.0, 1.0),
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
        submeshes: vec![Submesh {
            first_index: 0,
            index_count: 6,
            material,
        }],
        bounds: Sphere::new(Vec3::ZERO, 2f32.sqrt()),
        virtual_geometry: None,
        page_source: None,
    }
}

/// A 4×4 texture of one constant BC block, with its 1×1… mips the same block.
fn constant_texture(name: &str, format: PixelFormat, block: &[u8]) -> TextureAsset {
    TextureAsset {
        guid: Guid::from_u128(1),
        name: name.into(),
        format,
        width: 4,
        height: 4,
        mips: vec![block.to_vec(); 3],
        virtual_texture: None,
        roughness: None,
    }
}

/// BC4 block decoding to `value` everywhere (both endpoints equal).
fn bc4(value: u8) -> [u8; 8] {
    [value, value, 0, 0, 0, 0, 0, 0]
}

fn material(textures: Vec<(TextureSlot, TextureId)>) -> MaterialData {
    MaterialData {
        specular: 0.0, // diffuse only: brightness follows N.L alone
        ..MaterialData {
            textures,
            ..MaterialData::default_material()
        }
    }
}

struct Rig {
    device: Arc<fe_rhi_d3d12::Device>,
    presenter: GpuPresenter,
    scene: Scene,
}

impl Rig {
    fn new() -> Rig {
        Rig::on(ScenePath::Forward)
    }

    fn on(path: ScenePath) -> Rig {
        let device = Arc::new(device());
        let mut presenter = presenter(&device, PresentTarget::Offscreen, SIZE);
        presenter.enable_scene(&scene_library()).expect("scene");
        if path == ScenePath::Visibility {
            presenter
                .enable_visibility(&visibility_library())
                .expect("visibility");
            presenter.set_scene_path(path).expect("path");
            presenter.set_taa(false);
        }
        let mut scene = Scene::new();
        scene.background = [0.0; 3];
        scene.camera = Camera {
            position: Vec3::new(0.0, 0.0, 3.0),
            target: Vec3::ZERO,
            ..Camera::default()
        };
        Rig {
            device,
            presenter,
            scene,
        }
    }

    fn place(&mut self, mesh: MeshId) {
        self.scene.set(
            1,
            &InstanceDesc {
                mesh,
                transform: Affine3A::IDENTITY,
                color: [1.0; 3],
            },
        );
    }

    /// The centre pixel's red channel (sRGB-encoded frame) with the light coming from `light`.
    fn centre(&mut self, light: Vec3) -> u8 {
        self.scene.sun.direction = light.normalize();
        self.presenter
            .present_scene(&DrawList::default(), Some(&mut self.scene), SIZE)
            .expect("present");
        let image = self.presenter.capture().expect("capture").expect("frame");
        image.pixel(SIZE.0 / 2, SIZE.1 / 2)[0]
    }

    fn finish(self) {
        drop(self.presenter);
        assert_clean(&self.device);
    }
}

#[test]
fn srgb_base_color_textures_are_sampled_in_linear_light() {
    let mut rig = Rig::new();
    // sRGB code 188 is linear 0.5; fully lit, the frame encodes it back to 188.
    let texture = rig.scene.add_texture(TextureAsset {
        guid: Guid::from_u128(1),
        name: "gray".into(),
        format: PixelFormat::Rgba8Srgb,
        width: 1,
        height: 1,
        mips: vec![vec![188, 188, 188, 255]],
        virtual_texture: None,
        roughness: None,
    });
    let m = rig
        .scene
        .add_material(material(vec![(TextureSlot::BaseColor, texture)]));
    let mesh = rig.scene.add_mesh(quad(m));
    rig.place(mesh);
    let lit = rig.centre(Vec3::Z);
    assert!((187..=189).contains(&lit), "fully lit: {lit}");
    assert_eq!(rig.presenter.scene_renderer().unwrap().texture_count(), 1);
    rig.finish();
}

#[test]
fn bc4_occlusion_darkens_the_ambient_term_only() {
    let mut rig = Rig::new();
    let black = rig
        .scene
        .add_texture(constant_texture("ao", PixelFormat::Bc4, &bc4(0)));
    let plain = rig.scene.add_material(material(Vec::new()));
    let occluded = rig
        .scene
        .add_material(material(vec![(TextureSlot::Occlusion, black)]));
    let plain_mesh = rig.scene.add_mesh(quad(plain));
    let occluded_mesh = rig.scene.add_mesh(quad(occluded));
    // Light from behind: only the ambient term lights the quad.
    rig.place(plain_mesh);
    let ambient = rig.centre(-Vec3::Z);
    rig.place(occluded_mesh);
    let dark = rig.centre(-Vec3::Z);
    assert!(ambient > 100, "ambient alone: {ambient}");
    assert_eq!(dark, 0, "fully occluded ambient");
    // Direct light is not occluded: the direct share alone, 1 - ambient = 0.75 linear, which
    // the frame encodes as sRGB 225.
    let direct = rig.centre(Vec3::Z);
    assert!((224..=226).contains(&direct), "direct light: {direct}");
    rig.finish();
}

#[test]
fn normal_maps_tilt_towards_the_top_of_the_image() {
    let mut rig = Rig::new();
    // BC5: X = 0 (code 128), Y = +0.7 (code 217): tilted 45° towards the top of the image,
    // which is world +Y on this quad.
    let mut block = [0u8; 16];
    block[..8].copy_from_slice(&bc4(128));
    block[8..].copy_from_slice(&bc4(217));
    let normal = rig
        .scene
        .add_texture(constant_texture("tilted", PixelFormat::Bc5, &block));
    let flat = rig.scene.add_material(material(Vec::new()));
    let tilted = rig
        .scene
        .add_material(material(vec![(TextureSlot::Normal, normal)]));
    let flat_mesh = rig.scene.add_mesh(quad(flat));
    let tilted_mesh = rig.scene.add_mesh(quad(tilted));
    let from_above = Vec3::new(0.0, 1.0, 0.4);
    let from_below = Vec3::new(0.0, -1.0, 0.4);

    rig.place(flat_mesh);
    let (flat_above, flat_below) = (rig.centre(from_above), rig.centre(from_below));
    assert!(
        flat_above.abs_diff(flat_below) <= 1,
        "a flat normal is lit the same from above and below: {flat_above} vs {flat_below}"
    );
    rig.place(tilted_mesh);
    let (above, below) = (rig.centre(from_above), rig.centre(from_below));
    assert!(
        above > flat_above + 20 && below + 20 < flat_below,
        "the tilted normal faces the light from above: above {above}, below {below}, flat \
         {flat_above}"
    );
    rig.finish();
}

#[test]
fn draw_and_material_tables_upload_only_when_they_change() {
    let mut rig = Rig::new();
    let m = rig.scene.add_material(material(Vec::new()));
    let mesh = rig.scene.add_mesh(quad(m));
    rig.place(mesh);
    rig.centre(Vec3::Z);
    let uploads = || rig.presenter.scene_renderer().unwrap().table_uploads();
    let first = uploads();
    assert_eq!(first, 2, "both tables on the first frame");
    rig.centre(Vec3::Z);
    rig.centre(Vec3::new(0.0, 1.0, 1.0)); // the light is a frame constant, not a table
    assert_eq!(
        rig.presenter.scene_renderer().unwrap().table_uploads(),
        first
    );
    // Another instance of the quad grows only its own list, the last one: no draw moves.
    let at = |x: f32| Affine3A::from_translation(Vec3::new(x, 0.0, 0.0));
    rig.scene.set(
        2,
        &InstanceDesc {
            mesh,
            transform: at(5.0),
            color: [1.0; 3],
        },
    );
    rig.centre(Vec3::Z);
    assert_eq!(
        rig.presenter.scene_renderer().unwrap().table_uploads(),
        first
    );
    // A cube (mesh 0) shifts every later draw's list: the draw table changes, materials not.
    rig.scene.set(
        3,
        &InstanceDesc {
            mesh: fe_render::mesh::BuiltinMesh::Cube.id(),
            transform: at(-5.0),
            color: [1.0; 3],
        },
    );
    rig.centre(Vec3::Z);
    assert_eq!(
        rig.presenter.scene_renderer().unwrap().table_uploads(),
        first + 1
    );
    rig.finish();
}

/// Material instances (D-031): an instance renders as its parent with its overrides, follows
/// the parent's other changes, and changing one uploads only the bytes that changed in its
/// parameter block, never the table.
#[test]
fn material_instances_override_their_parent_and_upload_only_their_block() {
    let mut rig = Rig::new();
    let grey = MaterialData {
        base_color: [0.5, 0.5, 0.5, 1.0],
        ..material(Vec::new())
    };
    let parent = rig.scene.add_material(grey);
    // Other materials around it, so the table is bigger than the change.
    for _ in 0..200 {
        rig.scene.add_material_instance(parent).unwrap();
    }
    let instance = rig.scene.add_material_instance(parent).unwrap();
    let mesh = rig.scene.add_mesh(quad(instance));
    rig.place(mesh);
    let grey_lit = rig.centre(Vec3::Z);
    assert!(grey_lit > 60 && grey_lit < 250, "{grey_lit}");

    // The parent's change reaches the instance.
    rig.scene
        .set_material_param(parent, MaterialParam::BaseColor([0.25, 0.25, 0.25, 1.0]));
    let darker = rig.centre(Vec3::Z);
    assert!(darker + 20 < grey_lit, "{darker} vs {grey_lit}");

    // An override: one block's changed bytes, not the table.
    let renderer = |rig: &Rig| rig.presenter.scene_renderer().unwrap().table_upload_bytes();
    let bytes = renderer(&rig);
    rig.scene
        .set_material_param(instance, MaterialParam::BaseColor([1.0, 1.0, 1.0, 1.0]));
    let white = rig.centre(Vec3::Z);
    assert!(white > grey_lit + 20, "{white} vs {grey_lit}");
    let uploaded = renderer(&rig) - bytes;
    // Base colour is the block's first 16 bytes (its alpha unchanged): one aligned span.
    assert!(uploaded <= fe_render::types::GpuMaterial::SIZE as u64);
    assert_eq!(uploaded, 16, "bytes uploaded for one override");

    // The parent changes again, and hot reload replaces it: the override stays.
    rig.scene
        .set_material_param(parent, MaterialParam::BaseColor([0.1, 0.1, 0.1, 1.0]));
    assert_eq!(rig.centre(Vec3::Z), white);
    rig.scene.set_material(parent, material(Vec::new()));
    assert_eq!(rig.centre(Vec3::Z), white);
    rig.finish();
}

/// Per-instance material remaps (D-031: a placement's material overrides) on both scene paths:
/// the instance renders its mesh's material as the remapped one, a remap to an alpha-tested
/// material cuts out geometry whose own material is opaque (the visibility path keeps such
/// clusters off the software rasterizer, which does not alpha test), and an empty remap
/// renders the mesh's own material again.
#[test]
fn instance_material_remaps_render_on_both_scene_paths() {
    for path in [ScenePath::Forward, ScenePath::Visibility] {
        let mut rig = Rig::on(path);
        let grey = rig.scene.add_material(MaterialData {
            base_color: [0.5, 0.5, 0.5, 1.0],
            ..material(Vec::new())
        });
        let white = rig.scene.add_material(MaterialData {
            base_color: [1.0; 4],
            ..material(Vec::new())
        });
        let cutout = rig.scene.add_material(MaterialData {
            base_color: [1.0, 1.0, 1.0, 0.0],
            alpha_cutoff: 0.5,
            ..material(Vec::new())
        });
        let mesh = rig.scene.add_mesh(quad(grey));
        // Small on screen (about 9 pixels): the software rasterizer's on the visibility path.
        rig.scene.set(
            1,
            &InstanceDesc {
                mesh,
                transform: Affine3A::from_scale(Vec3::splat(0.25)),
                color: [1.0; 3],
            },
        );
        let grey_lit = rig.centre(Vec3::Z);
        assert!(grey_lit > 60 && grey_lit < 250, "{path:?}: {grey_lit}");
        assert!(rig.scene.set_instance_materials(1, &[(grey, white)]));
        let white_lit = rig.centre(Vec3::Z);
        assert!(
            white_lit > grey_lit + 20,
            "{path:?}: {white_lit} vs {grey_lit}"
        );
        assert!(rig.scene.set_instance_materials(1, &[(grey, cutout)]));
        assert_eq!(
            rig.centre(Vec3::Z),
            0,
            "{path:?}: cut out, the background shows"
        );
        assert!(rig.scene.set_instance_materials(1, &[]));
        assert_eq!(
            rig.centre(Vec3::Z),
            grey_lit,
            "{path:?}: its own material again"
        );
        rig.finish();
    }
}

/// The unlit program (D-031): an unlit quad shows its base colour plus its emissive, display-
/// referred like emissive, whatever the light; a lit quad beside it still follows the light. On
/// the visibility path the two programs make shading classify into bins.
#[test]
fn unlit_materials_show_their_colour_whatever_the_light() {
    // Linear 0.25 + 0.25 emissive in red: 0.5, sRGB-encoded.
    let expected = ((1.055 * 0.5f32.powf(1.0 / 2.4) - 0.055) * 255.0).round() as i32;
    for path in [ScenePath::Forward, ScenePath::Visibility] {
        let mut rig = Rig::on(path);
        let unlit = rig.scene.add_material(MaterialData {
            base_color: [0.25, 0.5, 0.75, 1.0],
            emissive: [0.25, 0.0, 0.0],
            shading: ShadingModel::Unlit,
            ..material(Vec::new())
        });
        let lit = rig.scene.add_material(MaterialData {
            base_color: [0.5, 0.5, 0.5, 1.0],
            ..material(Vec::new())
        });
        let unlit_mesh = rig.scene.add_mesh(quad(unlit));
        let lit_mesh = rig.scene.add_mesh(quad(lit));
        rig.scene.set(
            1,
            &InstanceDesc {
                mesh: unlit_mesh,
                transform: Affine3A::from_scale(Vec3::splat(0.3)),
                color: [1.0; 3],
            },
        );
        rig.scene.set(
            2,
            &InstanceDesc {
                mesh: lit_mesh,
                transform: Affine3A::from_scale_rotation_translation(
                    Vec3::splat(0.3),
                    fe_math::Quat::IDENTITY,
                    Vec3::new(0.8, 0.0, 0.0),
                ),
                color: [1.0; 3],
            },
        );
        let frame = |rig: &mut Rig, light: Vec3| {
            rig.centre(light);
            rig.presenter.capture().expect("capture").expect("frame")
        };
        let front = frame(&mut rig, Vec3::Z);
        let behind = frame(&mut rig, -Vec3::Z);
        let (cx, cy) = (SIZE.0 / 2, SIZE.1 / 2);
        for image in [&front, &behind] {
            let red = i32::from(image.pixel(cx, cy)[0]);
            assert!(
                (red - expected).abs() <= 1,
                "{path:?}: unlit red {red}, expected {expected}"
            );
        }
        let lit_changed = (0..SIZE.1)
            .flat_map(|y| (cx + 4..SIZE.0).map(move |x| (x, y)))
            .filter(|&(x, y)| front.pixel(x, y)[0] > behind.pixel(x, y)[0] + 20)
            .count();
        assert!(lit_changed > 4, "{path:?}: the lit quad follows the light");
        if path == ScenePath::Visibility {
            // Timings arrive a few frames late.
            for _ in 0..3 {
                rig.centre(Vec3::Z);
            }
            let timings = rig.presenter.gpu_timings();
            assert!(
                timings.iter().any(|t| t.name == "vis-classify"),
                "two programs classify: {timings:?}"
            );
        }
        rig.finish();
    }
}

/// Ray hits see the unlit program as emission only: the hit shading view shows an unlit
/// quad's base colour plus emissive, lit from the front or not at all.
#[test]
fn ray_hits_shade_unlit_materials_as_emission_only() {
    let device = Arc::new(device());
    let mut p = rt_presenter(&device, SIZE, DebugView::RtShading);
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.camera = Camera {
        position: Vec3::new(0.0, 0.0, 3.0),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    let unlit = scene.add_material(MaterialData {
        base_color: [0.25, 0.5, 0.75, 1.0],
        emissive: [0.25, 0.0, 0.0],
        shading: ShadingModel::Unlit,
        ..material(Vec::new())
    });
    let mesh = scene.add_mesh(quad(unlit));
    scene.set(
        1,
        &InstanceDesc {
            mesh,
            transform: Affine3A::IDENTITY,
            color: [1.0; 3],
        },
    );
    let centre = (SIZE.1 / 2 * SIZE.0 + SIZE.0 / 2) as usize;
    for light in [Vec3::Z, -Vec3::Z] {
        scene.sun.direction = light;
        // A few frames: the mesh's BLAS builds once the TLAS selects the instance.
        let mut view = Vec::new();
        for _ in 0..4 {
            view = capture(&mut p, &mut scene, &["rt_view"]).remove(0);
        }
        let rgb = view[centre];
        for (c, want) in [0.5f32, 0.5, 0.75].into_iter().enumerate() {
            assert!(
                (rgb[c] - want).abs() < 0.01 * want,
                "light {light}: channel {c} {} for {want}",
                rgb[c]
            );
        }
    }
    drop(p);
    assert_clean(&device);
}

/// The clear coat (D-031) under a uniform sky, on the visibility path's standard-coat bin: the
/// raster's split-sum coat and base match the scene reference path tracer, which samples the
/// same BSDF (the coat lobe through its visible normals), over a sphere seen whole; the forward
/// path's coat is near the visibility path's. Without the coat the same comparison is the
/// control; the coat must also visibly brighten the sphere.
#[test]
fn clear_coat_matches_the_reference_under_a_uniform_sky() {
    let device = Arc::new(device());
    let size = (48u32, 48u32);
    let mut means = Vec::new();
    for coat in [0.0f32, 1.0] {
        let mut scene = Scene::new();
        scene.background = [0.0; 3];
        scene.exposure = 1.0;
        scene.sun.illuminance = 0.0;
        scene.sky = [1.0; 3];
        scene.camera = Camera {
            position: Vec3::new(0.0, 0.0, 3.2),
            target: Vec3::ZERO,
            ..Camera::default()
        };
        let material = scene.add_material(MaterialData {
            base_color: [0.6, 0.15, 0.1, 1.0],
            roughness: 0.7,
            specular: 1.0,
            coat,
            coat_roughness: 0.15,
            ..MaterialData::default_material()
        });
        let mut sphere = fe_render::mesh::builtin_meshes()
            .into_iter()
            .find(|m| m.name == "sphere")
            .expect("sphere");
        sphere.submeshes[0].material = material;
        let mesh = scene.add_mesh(sphere);
        scene.set(
            1,
            &InstanceDesc {
                mesh,
                transform: Affine3A::from_scale(Vec3::splat(2.0)),
                color: [1.0; 3],
            },
        );
        // The forward path's frame (the presenter's), then the visibility path's.
        let mut p = rt_presenter(&device, size, DebugView::Off);
        // The reference is single scattering.
        p.set_energy_compensation(false);
        run(&mut p, &mut scene, 2);
        let forward = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
        p.set_scene_path(ScenePath::Visibility).expect("path");
        run(&mut p, &mut scene, 4);
        let raster = capture(&mut p, &mut scene, &["scene_color"]).remove(0);
        let sum = |image: &[[f32; 4]]| {
            image
                .iter()
                .map(|c| f64::from(c[0] + c[1] + c[2]))
                .sum::<f64>()
        };
        let paths = sum(&forward) / sum(&raster);
        // Specular antialiasing widens the smooth coat's lobe by each path's estimate of the
        // normals' variance (the forward path's from its pixel quads): 2.4% apart here, where
        // without the widening the paths agree within 1%.
        assert!(
            (paths - 1.0).abs() < 0.03,
            "coat {coat}: forward / visibility {paths}"
        );
        if coat > 0.0 {
            assert!(
                p.gpu_timings().iter().any(|t| t.name == "vis-classify"),
                "the coat classifies"
            );
        }
        p.set_debug_view(DebugView::Reference);
        let reference = scene_reference(
            &mut p,
            &mut scene,
            SceneReference {
                samples_per_frame: 64,
                max_samples: 256,
                max_depth: 1,
                roulette_depth: 16,
                pixel_center: true,
                ..SceneReference::default()
            },
        );
        // Pixels inside the sphere: they and their neighbours covered in both images.
        let (w, h) = (size.0 as usize, size.1 as usize);
        let covered = |i: usize| raster[i][0] > 0.0 && reference.mean[i][0] > 0.0;
        let mut errors = Vec::new();
        let (mut sum_raster, mut sum_reference) = (0.0f64, 0.0f64);
        for y in 1..h - 1 {
            for x in 1..w - 1 {
                let i = y * w + x;
                if ![i, i - 1, i + 1, i - w, i + w].into_iter().all(covered) {
                    continue;
                }
                for c in 0..3 {
                    let (a, b) = (raster[i][c], reference.mean[i][c]);
                    sum_raster += f64::from(a);
                    sum_reference += f64::from(b);
                    errors.push((a - b).abs() / b.max(1e-3));
                }
            }
        }
        assert!(
            errors.len() > 3 * 300,
            "coat {coat}: {} values",
            errors.len()
        );
        errors.sort_by(f32::total_cmp);
        let p90 = errors[errors.len() * 9 / 10];
        let ratio = sum_raster / sum_reference;
        println!("coat {coat}: raster / reference {ratio:.4}, 90th percentile error {p90:.4}");
        assert!((ratio - 1.0).abs() < 0.02, "coat {coat}: ratio {ratio}");
        assert!(p90 < 0.05, "coat {coat}: 90th percentile error {p90}");
        means.push(sum_reference);
        drop(p);
    }
    assert!(
        means[1] > means[0] * 1.03,
        "the coat adds its reflection: {means:?}"
    );
    assert_clean(&device);
}

/// Ray queries see an instance's material remap: a remap to an alpha-tested material makes
/// the instance's opaque geometry testable (`FORCE_NON_OPAQUE`), so rays pass through where it
/// cuts out, and clearing the remap makes it opaque again.
#[test]
fn ray_queries_alpha_test_remapped_materials() {
    let device = Arc::new(device());
    let mut p = rt_presenter(&device, SIZE, DebugView::RayTraced);
    let mut scene = Scene::new();
    scene.background = [0.0; 3];
    scene.camera = Camera {
        position: Vec3::new(0.0, 0.0, 3.0),
        target: Vec3::ZERO,
        ..Camera::default()
    };
    let opaque = scene.add_material(material(Vec::new()));
    let cutout = scene.add_material(MaterialData {
        base_color: [1.0, 1.0, 1.0, 0.0],
        alpha_cutoff: 0.5,
        ..material(Vec::new())
    });
    let mesh = scene.add_mesh(quad(opaque));
    scene.set(
        1,
        &InstanceDesc {
            mesh,
            transform: Affine3A::IDENTITY,
            color: [1.0; 3],
        },
    );
    // The view's alpha is the hit instance's slot + 1 (0: a miss).
    let mut centre = |scene: &mut Scene| {
        let images = capture(&mut p, scene, &["rt_view"]);
        images[0][(SIZE.1 / 2 * SIZE.0 + SIZE.0 / 2) as usize][3].round() as u32
    };
    // A few frames: the mesh's BLAS builds once the TLAS selects the instance.
    for _ in 0..3 {
        centre(&mut scene);
    }
    assert_eq!(centre(&mut scene), 1, "the quad is hit");
    assert!(scene.set_instance_materials(1, &[(opaque, cutout)]));
    assert_eq!(
        centre(&mut scene),
        0,
        "the ray passes where the remap cuts out"
    );
    assert!(scene.set_instance_materials(1, &[]));
    assert_eq!(centre(&mut scene), 1, "opaque again");
    drop(p);
    assert_clean(&device);
}
