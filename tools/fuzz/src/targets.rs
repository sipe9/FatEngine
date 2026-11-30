//! The fuzz targets and their seeds.

use std::path::PathBuf;
use std::sync::OnceLock;

use fe_asset::Guid;
use fe_asset::manifest::{AssetKind, ContentManifest, FORMAT_VERSION, ManifestEntry};

use crate::Target;

/// A scratch directory for targets that read files.
fn scratch() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("fe-fuzz-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    })
}

fn thread_file(name: &str) -> PathBuf {
    // One file per thread: tests run targets in parallel.
    let id = format!("{:?}", std::thread::current().id())
        .replace(|c: char| !c.is_ascii_alphanumeric(), "");
    let dir = scratch().join(id);
    let _ = std::fs::create_dir_all(&dir);
    dir.join(name)
}

// ---------------------------------------------------------------------------------------------
// .fpak

fn pak_run(data: &[u8]) {
    let path = thread_file("in.fpak");
    if std::fs::write(&path, data).is_err() {
        return;
    }
    if let Ok(pak) = fe_io::pak::PakFile::open(&path) {
        for e in pak.entries().to_vec() {
            let _ = pak.read_entry(&e);
        }
    }
}

fn pak_seeds() -> Vec<Vec<u8>> {
    let Ok(dir) = tempfile::tempdir() else {
        return Vec::new();
    };
    let mut manifest = ContentManifest {
        format_version: FORMAT_VERSION,
        project: "Fuzz".into(),
        project_guid: Guid::from_u128(1),
        platform: "Win64".into(),
        config: "test".into(),
        startup_map: "Maps/A".into(),
        assets: Vec::new(),
    };
    for (n, kind) in [
        (2u128, AssetKind::Map),
        (3, AssetKind::Texture),
        (4, AssetKind::Mesh),
    ] {
        let file = format!("a{n}.bin");
        let bytes: Vec<u8> = if n == 3 {
            (0..300_000).map(|i| ((i / 9) % 256) as u8).collect()
        } else {
            format!("asset {n} ").repeat(500).into_bytes()
        };
        let _ = std::fs::write(dir.path().join(&file), bytes);
        manifest.assets.push(ManifestEntry {
            guid: Guid::from_u128(n),
            kind,
            name: format!("Maps/A{n}"),
            file,
        });
    }
    let _ = std::fs::write(
        dir.path().join(fe_asset::manifest::FILE_NAME),
        manifest.to_toml(),
    );
    let mut seeds = Vec::new();
    for gdeflate in [false, true] {
        let out = dir.path().join(format!("out{gdeflate}.fpak"));
        let options = fe_cook::pak::PakOptions {
            gpu_compression: gdeflate,
            ..fe_cook::pak::PakOptions::default()
        };
        if fe_cook::pak::write_pak(dir.path(), &out, &options).is_ok()
            && let Ok(bytes) = std::fs::read(&out)
        {
            seeds.push(bytes);
        }
    }
    seeds
}

// ---------------------------------------------------------------------------------------------
// GDeflate

const GDEFLATE_LIMIT: usize = 16 << 20;

fn gdeflate_run(data: &[u8]) {
    // The expected size comes from a verified table of contents in real use; cap what the
    // header may ask for so the fuzzer measures decoding, not allocation.
    if let Ok(size) = fe_io::gdeflate::uncompressed_size(data)
        && size <= GDEFLATE_LIMIT
    {
        let _ = fe_io::gdeflate::decompress(data, size);
    }
}

fn gdeflate_seeds() -> Vec<Vec<u8>> {
    [100usize, 70_000, 5 * 65_536 + 3]
        .iter()
        .filter_map(|&n| {
            let data: Vec<u8> = (0..n)
                .map(|i| ((i * 7) % 251) as u8 ^ (i / 300) as u8)
                .collect();
            fe_io::gdeflate::compress(&data, 9).ok()
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Images

fn image_run(data: &[u8]) {
    let _ = fe_import::textures::probe(data, "in.png");
    let _ = fe_import::textures::probe(data, "in.tga");
}

fn png(width: u32, height: u32, color: png::ColorType) -> Vec<u8> {
    let channels = match color {
        png::ColorType::Grayscale => 1,
        png::ColorType::Rgba => 4,
        _ => 3,
    };
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        if let Ok(mut writer) = encoder.write_header() {
            let _ = writer.write_image_data(&vec![77u8; (width * height * channels) as usize]);
        }
    }
    out
}

fn image_seeds() -> Vec<Vec<u8>> {
    vec![
        png(4, 4, png::ColorType::Rgb),
        png(3, 5, png::ColorType::Rgba),
        png(8, 2, png::ColorType::Grayscale),
    ]
}

// ---------------------------------------------------------------------------------------------
// Importers

const MTL_MARKER: &[u8] = b"\n#MTL\n";

fn import_file(name: &str, data: &[u8], extra: Option<(&str, &[u8])>) {
    let path = thread_file(name);
    if std::fs::write(&path, data).is_err() {
        return;
    }
    if let Some((extra_name, extra_bytes)) = extra {
        let _ = std::fs::write(path.with_file_name(extra_name), extra_bytes);
    }
    let ext = name.rsplit('.').next().unwrap_or("");
    for importer in fe_import::importers() {
        if importer.extensions().contains(&ext)
            && let Ok(mut reader) = fe_import::SourceReader::new(&path)
        {
            let settings = importer.default_settings();
            let _ = importer.import(&mut reader, &settings);
        }
    }
}

fn obj_run(data: &[u8]) {
    // OBJ text, optionally followed by the MTL it uses after a marker line.
    match data.windows(MTL_MARKER.len()).position(|w| w == MTL_MARKER) {
        Some(at) => import_file(
            "in.obj",
            &data[..at],
            Some(("in.mtl", &data[at + MTL_MARKER.len()..])),
        ),
        None => import_file("in.obj", data, None),
    }
}

fn obj_seeds() -> Vec<Vec<u8>> {
    let obj = "mtllib in.mtl\no Cube\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nv 0 0 1\nv 1 0 1\n\
               vt 0 0\nvt 1 0\nvt 1 1\nvn 0 0 1\nusemtl A\nf 1/1/1 2/2/1 3/3/1 4/1/1\n\
               usemtl B\nf -1//1 -2//1 -3//1\nf 5 6 2\nl 1 2\n";
    let mtl = "newmtl A\nKd 0.8 0.5 0.2\nNs 120\nd 0.9\nmap_Kd -bm 1 tex.png\nnewmtl B\nPr 0.3\nPm 1\nbump n_normal.png\n";
    vec![
        obj.as_bytes().to_vec(),
        [obj.as_bytes(), MTL_MARKER, mtl.as_bytes()].concat(),
    ]
}

fn fbx_run(data: &[u8]) {
    import_file("in.fbx", data, None);
}

fn fbx_seeds() -> Vec<Vec<u8>> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../import/testdata/quad.fbx");
    std::fs::read(path).into_iter().collect()
}

/// USD text, binary and package files (openusd), by their magic.
fn usd_run(data: &[u8]) {
    let name = if data.starts_with(b"PXR-USDC") {
        "in.usdc"
    } else if data.starts_with(b"PK") {
        "in.usdz"
    } else {
        "in.usda"
    };
    import_file(name, data, None);
}

fn usd_seeds() -> Vec<Vec<u8>> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../import/testdata");
    ["quad.usda", "quad_materials.usda"]
        .iter()
        .filter_map(|f| std::fs::read(dir.join(f)).ok())
        .collect()
}

fn gltf_run(data: &[u8]) {
    let name = if data.first() == Some(&b'{') {
        "in.gltf"
    } else {
        "in.glb"
    };
    import_file(name, data, None);
}

fn gltf_json(buffer_uri: &str, image_uri: &str) -> String {
    format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
"nodes":[{{"name":"Root","translation":[1,2,3],"children":[1]}},{{"name":"Leaf","mesh":0}}],
"meshes":[{{"name":"Tri","primitives":[{{"attributes":{{"POSITION":1,"TEXCOORD_0":2}},"indices":0,"material":0}}]}}],
"materials":[{{"name":"Red","pbrMetallicRoughness":{{"baseColorFactor":[1,0,0,1],"baseColorTexture":{{"index":0}}}}}}],
"textures":[{{"source":0}}],"images":[{{"uri":"{image_uri}"}}],
"buffers":[{{"byteLength":68,"uri":"{buffer_uri}"}}],
"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":6}},{{"buffer":0,"byteOffset":8,"byteLength":36}},{{"buffer":0,"byteOffset":44,"byteLength":24}}],
"accessors":[{{"bufferView":0,"componentType":5123,"count":3,"type":"SCALAR"}},
{{"bufferView":1,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}},
{{"bufferView":2,"componentType":5126,"count":3,"type":"VEC2"}}]}}"#
    )
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for k in 0..4 {
            if k <= c.len() {
                out.push(A[((n >> (18 - 6 * k)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn gltf_seeds() -> Vec<Vec<u8>> {
    let mut buffer = Vec::new();
    for i in [0u16, 1, 2] {
        buffer.extend(i.to_le_bytes());
    }
    buffer.extend([0, 0]);
    for v in [
        0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0,
    ] {
        buffer.extend(v.to_le_bytes());
    }
    let image = png(2, 2, png::ColorType::Rgba);
    let json = gltf_json(
        &format!("data:application/octet-stream;base64,{}", base64(&buffer)),
        &format!("data:image/png;base64,{}", base64(&image)),
    );
    // The same content as a GLB.
    let glb_json = gltf_json("data:,", "data:,").replace(r#","uri":"data:,""#, "");
    let mut j = glb_json.into_bytes();
    while !j.len().is_multiple_of(4) {
        j.push(b' ');
    }
    let mut bin = buffer.clone();
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let mut glb = Vec::new();
    glb.extend(b"glTF");
    glb.extend(2u32.to_le_bytes());
    glb.extend(((12 + 8 + j.len() + 8 + bin.len()) as u32).to_le_bytes());
    glb.extend((j.len() as u32).to_le_bytes());
    glb.extend(0x4E4F_534Au32.to_le_bytes());
    glb.extend(&j);
    glb.extend((bin.len() as u32).to_le_bytes());
    glb.extend(0x004E_4942u32.to_le_bytes());
    glb.extend(&bin);
    vec![json.into_bytes(), glb]
}

// ---------------------------------------------------------------------------------------------
// Intermediate files and manifests

fn intermediate_run(data: &[u8]) {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let path = std::path::Path::new("fuzz");
    for ext in fe_cook::imported::EXTENSIONS {
        let _ = fe_cook::imported::canonicalize(ext, text, path);
    }
    let _ = fe_cook::MapSource::parse(text, path);
    if let Ok(mesh) = fe_cook::imported::parse::<fe_cook::imported::MeshSource>(text, path) {
        // Decoding against the header's own layout with arbitrary sidecar bytes.
        let _ = mesh.decode(data);
    }
}

fn intermediate_seeds() -> Vec<Vec<u8>> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/SampleGame/Content");
    let mut seeds = Vec::new();
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|e| {
                ["fmesh", "fmat", "ftex", "fscene", "fmap"]
                    .iter()
                    .any(|x| e == *x)
            }) && let Ok(bytes) = std::fs::read(&p)
                && bytes.len() < 64 * 1024
            {
                seeds.push(bytes);
            }
        }
    }
    seeds.sort();
    seeds.truncate(24);
    seeds
}

fn manifest_run(data: &[u8]) {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = ContentManifest::parse(text);
    }
}

fn manifest_seeds() -> Vec<Vec<u8>> {
    let mut m = ContentManifest {
        format_version: FORMAT_VERSION,
        project: "Fuzz".into(),
        project_guid: Guid::from_u128(1),
        platform: "Win64".into(),
        config: "test".into(),
        startup_map: "Maps/A".into(),
        assets: Vec::new(),
    };
    for n in 2..6u128 {
        m.assets.push(ManifestEntry {
            guid: Guid::from_u128(n),
            kind: AssetKind::Texture,
            name: format!("T/{n}"),
            file: format!("T/{n}.ftexc"),
        });
    }
    vec![m.to_toml().into_bytes()]
}

// ---------------------------------------------------------------------------------------------
// Cooked assets (runtime decoders)

fn cooked_run(data: &[u8]) {
    let _ = fe_asset::mesh::decode(data);
    let _ = fe_asset::texture::decode(data);
    let _ = fe_asset::material::decode(data);
    let _ = fe_asset::scene::decode(data);
    let _ = fe_asset::map::decode(data);
    let _ = fe_asset::font::decode(data);
    let _ = fe_asset::shader::decode(data);
}

/// Cooked SampleGame files when a cook exists (`fe cook` / `fe ci`), small ones only.
fn cooked_seeds() -> Vec<Vec<u8>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Cooked/SampleGame");
    let mut seeds = Vec::new();
    let mut stack = vec![root];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|e| e != "toml" && e != "json")
                && let Ok(bytes) = std::fs::read(&p)
                && bytes.len() < 256 * 1024
            {
                seeds.push(bytes);
            }
        }
    }
    seeds.sort();
    seeds.dedup();
    seeds.truncate(24);
    if seeds.is_empty() {
        seeds.push(b"FECOOKED".to_vec());
    }
    seeds
}

/// Every target.
pub fn all() -> Vec<Target> {
    vec![
        Target {
            name: "pak",
            max_len: 1 << 20,
            run: pak_run,
            seeds: pak_seeds,
        },
        Target {
            name: "gdeflate",
            max_len: 1 << 20,
            run: gdeflate_run,
            seeds: gdeflate_seeds,
        },
        Target {
            name: "image",
            max_len: 1 << 16,
            run: image_run,
            seeds: image_seeds,
        },
        Target {
            name: "obj",
            max_len: 1 << 16,
            run: obj_run,
            seeds: obj_seeds,
        },
        Target {
            name: "fbx",
            max_len: 1 << 16,
            run: fbx_run,
            seeds: fbx_seeds,
        },
        Target {
            name: "usd",
            max_len: 1 << 16,
            run: usd_run,
            seeds: usd_seeds,
        },
        Target {
            name: "gltf",
            max_len: 1 << 16,
            run: gltf_run,
            seeds: gltf_seeds,
        },
        Target {
            name: "intermediate",
            max_len: 1 << 16,
            run: intermediate_run,
            seeds: intermediate_seeds,
        },
        Target {
            name: "manifest",
            max_len: 1 << 16,
            run: manifest_run,
            seeds: manifest_seeds,
        },
        Target {
            name: "cooked",
            max_len: 1 << 18,
            run: cooked_run,
            seeds: cooked_seeds,
        },
    ]
}
