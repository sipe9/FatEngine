//! Scene materials (TESTING.md → Renderer, M3.4): loaded meshes draw through the indexed path
//! with their own materials; sRGB base color textures, BC4 occlusion and BC5 normal maps are
//! sampled as authored, and the normal-map convention (green up, texture coordinates from the
//! top left, MikkTSpace tangents) tilts normals the right way. WARP, validation on.

#![cfg(windows)]

mod common;

use std::sync::Arc;

use common::{assert_clean, device, presenter, scene_library};
use fe_asset::Guid;
use fe_asset::material::TextureSlot;
use fe_asset::texture::{PixelFormat, TextureAsset};
use fe_gpu_types::GpuType;
use fe_math::{Affine3A, Camera, Sphere, Vec3};
use fe_platform::DrawList;
use fe_render::mesh::{
    MaterialData, MaterialId, MaterialParam, MeshData, MeshId, Submesh, TextureId,
};
use fe_render::scene::{InstanceDesc, Scene};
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
        let device = Arc::new(device());
        let mut presenter = presenter(&device, PresentTarget::Offscreen, SIZE);
        presenter.enable_scene(&scene_library()).expect("scene");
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
