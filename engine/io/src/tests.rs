//! Loader tests with an in-memory source whose reads can be held back per GUID (deterministic
//! "still loading" states) and counted.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use fe_asset::Guid;
use fe_asset::manifest::AssetKind;
use fe_asset::material::{AlphaMode, MaterialAsset, MaterialTexture, TextureSlot};
use fe_asset::mesh::{Aabb, Indices, MeshAsset, MeshSubmesh};
use fe_asset::scene::{SceneAsset, SceneNode};
use fe_asset::texture::{PixelFormat, TextureAsset};
use fe_core::jobs::JobSystem;

use crate::{AssetLoader, AssetSource, Cooked, Handle, IoError, LoadState};

const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Default)]
struct MemorySource {
    assets: HashMap<Guid, (AssetKind, Vec<u8>)>,
    held: Mutex<HashSet<Guid>>,
    released: Condvar,
    reads: Mutex<HashMap<Guid, u32>>,
    panic_on: Option<Guid>,
}

impl MemorySource {
    fn hold(&self, guid: Guid) {
        self.held.lock().unwrap().insert(guid);
    }

    fn release(&self, guid: Guid) {
        self.held.lock().unwrap().remove(&guid);
        self.released.notify_all();
    }

    fn reads(&self, guid: Guid) -> u32 {
        self.reads.lock().unwrap().get(&guid).copied().unwrap_or(0)
    }

    fn total_reads(&self) -> u32 {
        self.reads.lock().unwrap().values().sum()
    }
}

impl AssetSource for MemorySource {
    fn load(&self, guid: Guid) -> Result<Cooked, IoError> {
        assert!(self.panic_on != Some(guid), "simulated source failure");
        let mut held = self.held.lock().unwrap();
        while held.contains(&guid) {
            held = self.released.wait(held).unwrap();
        }
        drop(held);
        *self.reads.lock().unwrap().entry(guid).or_default() += 1;
        let (kind, bytes) = self
            .assets
            .get(&guid)
            .cloned()
            .ok_or_else(|| IoError::NotFound(guid.to_string()))?;
        Ok(Cooked {
            kind,
            bytes,
            origin: format!("memory:{guid}"),
        })
    }
}

fn g(n: u128) -> Guid {
    Guid::from_u128(n)
}

fn texture(guid: u128) -> (Guid, (AssetKind, Vec<u8>)) {
    let t = TextureAsset {
        guid: g(guid),
        name: format!("t{guid}"),
        format: PixelFormat::Rgba8,
        width: 1,
        height: 1,
        mips: vec![vec![1, 2, 3, 4]],
        virtual_texture: None,
        roughness: None,
    };
    (g(guid), (AssetKind::Texture, fe_asset::texture::encode(&t)))
}

fn material(guid: u128, textures: &[u128]) -> (Guid, (AssetKind, Vec<u8>)) {
    let m = MaterialAsset {
        guid: g(guid),
        name: format!("m{guid}"),
        base_color: [1.0; 4],
        metallic: 0.0,
        roughness: 1.0,
        emissive: [0.0; 3],
        shading: fe_asset::material::ShadingModel::Standard,
        coat: 0.0,
        coat_roughness: 0.1,
        alpha_mode: AlphaMode::Opaque,
        alpha_cutoff: 0.5,
        double_sided: false,
        composed: None,
        textures: textures
            .iter()
            .zip([
                TextureSlot::BaseColor,
                TextureSlot::Normal,
                TextureSlot::Occlusion,
            ])
            .map(|(&t, slot)| MaterialTexture {
                slot,
                texture: g(t),
                uv: 0,
            })
            .collect(),
    };
    (
        g(guid),
        (AssetKind::Material, fe_asset::material::encode(&m)),
    )
}

fn mesh(guid: u128, materials: &[u128]) -> (Guid, (AssetKind, Vec<u8>)) {
    let positions = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let bounds = Aabb::of(positions.iter().copied()).unwrap();
    let m = MeshAsset {
        guid: g(guid),
        name: format!("mesh{guid}"),
        bounds,
        vertex_count: 3,
        positions,
        normals: vec![[0.0, 0.0, 1.0]; 3],
        tangents: None,
        uv0: None,
        uv1: None,
        colors: None,
        indices: Indices::U16(vec![0, 1, 2]),
        submeshes: materials
            .iter()
            .map(|&mat| MeshSubmesh {
                slot: format!("s{mat}"),
                material: g(mat),
                first_index: 0,
                index_count: 3,
                bounds,
            })
            .collect(),
        virtual_geometry: None,
    };
    (g(guid), (AssetKind::Mesh, fe_asset::mesh::encode(&m)))
}

fn scene(guid: u128, meshes: &[u128]) -> (Guid, (AssetKind, Vec<u8>)) {
    let identity = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let s = SceneAsset {
        guid: g(guid),
        name: format!("scene{guid}"),
        nodes: meshes
            .iter()
            .map(|&m| SceneNode {
                name: format!("n{m}"),
                parent: None,
                translation: [0.0; 3],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
                world: identity,
                mesh: Some(g(m)),
                bounds: None,
            })
            .collect(),
        bounds: None,
    };
    (g(guid), (AssetKind::Scene, fe_asset::scene::encode(&s)))
}

/// Scene 1 → mesh 10 → material 20 → textures 30 and 31.
fn chain() -> MemorySource {
    MemorySource {
        assets: [
            scene(1, &[10]),
            mesh(10, &[20]),
            material(20, &[30, 31]),
            texture(30),
            texture(31),
        ]
        .into_iter()
        .collect(),
        ..MemorySource::default()
    }
}

fn loader(source: &Arc<MemorySource>) -> AssetLoader {
    AssetLoader::new(
        Arc::clone(source) as Arc<dyn AssetSource>,
        Arc::new(JobSystem::new(8)),
    )
}

fn wait<T: crate::LoadableAsset>(handle: &Handle<T>) -> Result<Arc<T>, IoError> {
    handle.wait_timeout(TIMEOUT).expect("load finished in time")
}

/// Waits for `live` assets: a load job may still be returning (holding its slot) for a moment
/// after its handle completed.
fn settle(loader: &AssetLoader, live: usize) {
    let deadline = std::time::Instant::now() + TIMEOUT;
    while loader.live_assets() != live {
        assert!(
            std::time::Instant::now() < deadline,
            "{} live assets, expected {live}",
            loader.live_assets()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn handles_return_at_once_and_become_ready_after_their_dependencies() {
    let source = Arc::new(chain());
    source.hold(g(31));
    let loader = loader(&source);
    let scene = loader.load::<SceneAsset>(g(1));
    assert_eq!(scene.state(), LoadState::Loading);
    // Everything but texture 31 arrives; the chain above it waits.
    let texture = loader.load::<TextureAsset>(g(30));
    assert_eq!(wait(&texture).expect("texture").name, "t30");
    std::thread::sleep(Duration::from_millis(50));
    let material = loader.load::<MaterialAsset>(g(20));
    assert_eq!(material.state(), LoadState::Loading, "waits for texture 31");
    assert_eq!(scene.state(), LoadState::Loading);
    assert!(scene.get().is_none());
    source.release(g(31));
    let loaded = wait(&scene).expect("scene");
    assert_eq!(loaded.name, "scene1");
    assert!(
        material.is_ready(),
        "dependencies are ready before dependents"
    );
    // Everything was read once; asking again is a cache hit, ready at once.
    assert_eq!(source.total_reads(), 5);
    let again = loader.load::<MeshAsset>(g(10));
    assert!(again.is_ready());
    let stats = loader.stats();
    assert_eq!(stats.reads, 5);
    assert!(stats.cache_hits >= 3, "{stats:?}");
}

#[test]
fn evicted_assets_are_read_again_and_old_handles_keep_theirs() {
    let source = Arc::new(chain());
    let loader = loader(&source);
    let first = loader.load::<TextureAsset>(g(30));
    let old = wait(&first).expect("texture");
    assert_eq!(source.reads(g(30)), 1);
    assert!(loader.evict(g(30)), "cached while a handle lives");
    let second = loader.load::<TextureAsset>(g(30));
    let new = wait(&second).expect("texture again");
    assert_eq!(source.reads(g(30)), 2, "read from the source again");
    assert!(!Arc::ptr_eq(&old, &new));
    assert_eq!(first.get().expect("old handle").name, "t30");
    assert!(!loader.evict(g(99)), "never loaded");
}

#[test]
fn concurrent_requests_share_one_load() {
    let source = Arc::new(chain());
    source.hold(g(1));
    let loader = loader(&source);
    let handles: Vec<Handle<SceneAsset>> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..16)
            .map(|_| s.spawn(|| loader.load::<SceneAsset>(g(1))))
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    source.release(g(1));
    let first = wait(&handles[0]).expect("scene");
    for h in &handles {
        assert!(
            Arc::ptr_eq(&wait(h).expect("scene"), &first),
            "one shared asset"
        );
    }
    assert_eq!(source.reads(g(1)), 1);
}

#[test]
fn shared_dependencies_load_once_and_drop_with_their_last_user() {
    // Two materials share texture 30; two meshes share material 20.
    let source = Arc::new(MemorySource {
        assets: [
            mesh(10, &[20, 21]),
            mesh(11, &[20]),
            material(20, &[30]),
            material(21, &[30, 31]),
            texture(30),
            texture(31),
        ]
        .into_iter()
        .collect(),
        ..MemorySource::default()
    });
    let loader = loader(&source);
    let a = loader.load::<MeshAsset>(g(10));
    let b = loader.load::<MeshAsset>(g(11));
    wait(&a).expect("a");
    wait(&b).expect("b");
    assert_eq!(source.reads(g(30)), 1);
    assert_eq!(source.reads(g(20)), 1);
    settle(&loader, 6);
    // Dependencies live as long as a dependent does: dropping mesh 10 frees it, material 21
    // and texture 31; mesh 11 keeps material 20 and texture 30.
    drop(a);
    settle(&loader, 3);
    drop(b);
    settle(&loader, 0);
    // Loading again reads again.
    wait(&loader.load::<MeshAsset>(g(11))).expect("reload");
    assert_eq!(source.reads(g(11)), 2);
}

#[test]
fn failures_propagate_with_the_chain_of_guids() {
    let mut source = chain();
    source.assets.remove(&g(31));
    let source = Arc::new(source);
    let loader = loader(&source);
    let scene = loader.load::<SceneAsset>(g(1));
    let err = wait(&scene).expect_err("texture 31 is missing");
    assert_eq!(scene.state(), LoadState::Failed);
    let text = err.to_string();
    for guid in [g(1), g(10), g(20)] {
        assert!(text.contains(&guid.to_string()), "{text}");
    }
    assert!(text.contains("not found"), "{text}");
    assert_eq!(scene.error(), Some(err));
    // The sibling texture still loaded and is usable on its own.
    assert!(loader.load::<TextureAsset>(g(30)).is_ready());
    assert_eq!(loader.stats().failed, 1);
}

#[test]
fn wrong_kinds_and_bad_bytes_are_errors_not_panics() {
    let mut source = chain();
    source
        .assets
        .insert(g(99), (AssetKind::Texture, b"not a texture".to_vec()));
    let source = Arc::new(source);
    let loader = loader(&source);
    // The source says texture; a mesh was requested.
    let wrong = loader.load::<MeshAsset>(g(30));
    assert!(matches!(
        wait(&wrong),
        Err(IoError::WrongKind {
            expected: AssetKind::Mesh,
            found: AssetKind::Texture,
            ..
        })
    ));
    // A live handle of another type for the same GUID.
    let texture = loader.load::<TextureAsset>(g(31));
    wait(&texture).expect("texture");
    let clash = loader.load::<MaterialAsset>(g(31));
    assert!(matches!(clash.error(), Some(IoError::WrongKind { .. })));
    assert!(texture.is_ready(), "the live handle is untouched");
    let garbage = loader.load::<TextureAsset>(g(99));
    assert!(matches!(wait(&garbage), Err(IoError::Cooked { .. })));
}

#[test]
fn a_panicking_source_fails_the_handle_and_its_dependents() {
    let mut source = chain();
    source.panic_on = Some(g(30));
    let source = Arc::new(source);
    let loader = loader(&source);
    let scene = loader.load::<SceneAsset>(g(1));
    let err = wait(&scene).expect_err("texture 30 panicked");
    assert!(
        err.to_string().contains("simulated source failure"),
        "{err}"
    );
}

#[test]
fn many_concurrent_loads_of_a_shared_graph_complete() {
    // 64 meshes, each with 3 of 16 materials, each with 2 of 8 textures.
    let mut assets: HashMap<Guid, (AssetKind, Vec<u8>)> = HashMap::new();
    for t in 0..8u128 {
        assets.extend([texture(1000 + t)]);
    }
    for m in 0..16u128 {
        assets.extend([material(500 + m, &[1000 + m % 8, 1000 + (m + 3) % 8])]);
    }
    for m in 0..64u128 {
        assets.extend([mesh(
            100 + m,
            &[500 + m % 16, 500 + (m + 5) % 16, 500 + (m * 7) % 16],
        )]);
    }
    let source = Arc::new(MemorySource {
        assets,
        ..MemorySource::default()
    });
    let loader = loader(&source);
    let handles: Vec<Handle<MeshAsset>> = (0..64u128)
        .map(|m| loader.load::<MeshAsset>(g(100 + m)))
        .collect();
    for h in &handles {
        wait(h).expect("mesh");
    }
    assert_eq!(
        source.total_reads(),
        64 + 16 + 8,
        "every asset read exactly once"
    );
}
