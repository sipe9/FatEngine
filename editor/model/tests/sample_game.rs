//! The model on SampleGame's real intermediate assets, with the cooker's source types as the
//! document kinds (as the editor will register them): every asset opens and would save
//! byte-identical (D-008 canonical form), edits save in schema order and pass the cooker's
//! validation, and edits the cooker would reject are rolled back.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use fe_cook::MapSource;
use fe_cook::imported::{
    MATERIAL_EXTENSION, MATERIAL_FORMAT, MESH_EXTENSION, MESH_FORMAT, MaterialSource, MeshSource,
    SCENE_EXTENSION, SCENE_FORMAT, SceneSource, TEXTURE_EXTENSION, TEXTURE_FORMAT, TextureSource,
};
use fe_editor_model::{EditError, EditorModel, Node, TypedKind};

fn content() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects/SampleGame/Content")
}

/// The editor's kinds for the formats the cooker reads.
fn model() -> EditorModel {
    let mut m = EditorModel::new();
    m.register_kind(Arc::new(
        TypedKind::<MapSource>::new("fmap", fe_cook::map_source::FORMAT, |map, file| {
            map.to_asset(file).map(|_| ()).map_err(|e| e.to_string())
        })
        .with_upgrade(fe_cook::map_source::upgrade),
    ));
    m.register_kind(Arc::new(TypedKind::<MeshSource>::new(
        MESH_EXTENSION,
        MESH_FORMAT,
        |s, _| s.validate(),
    )));
    m.register_kind(Arc::new(TypedKind::<MaterialSource>::new(
        MATERIAL_EXTENSION,
        MATERIAL_FORMAT,
        |s, _| s.validate(),
    )));
    m.register_kind(Arc::new(TypedKind::<TextureSource>::new(
        TEXTURE_EXTENSION,
        TEXTURE_FORMAT,
        |s, _| s.validate(),
    )));
    m.register_kind(Arc::new(TypedKind::<SceneSource>::new(
        SCENE_EXTENSION,
        SCENE_FORMAT,
        |s, _| s.validate(),
    )));
    m
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("content dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn every_sample_game_asset_opens_and_saves_byte_identical() {
    let mut m = model();
    let mut all = Vec::new();
    files(&content(), &mut all);
    all.sort();
    let mut opened = 0;
    for file in &all {
        let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !["fmap", "fmesh", "fmat", "ftex", "fscene"].contains(&ext) {
            continue;
        }
        let doc = m
            .open(file)
            .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        let text = std::fs::read_to_string(file).expect("read");
        assert_eq!(
            m.text(doc).expect("text"),
            text,
            "{} would not save byte-identical",
            file.display()
        );
        assert!(!m.is_dirty(doc).unwrap());
        opened += 1;
    }
    assert!(opened >= 90, "only {opened} assets");
}

#[test]
fn a_map_edit_saves_in_schema_order_and_the_cooker_reads_it() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("Boot.fmap");
    std::fs::copy(content().join("Maps/Boot.fmap"), &file).expect("copy");
    let mut m = model();
    let doc = m.open(&file).expect("open");

    m.transact("Tint", |tx| {
        tx.set(doc, "/settings/clear_color/0", 0.2f32)?;
        // Optional fields the file does not have yet: added at the end of their objects
        // here, saved where the schema puts them.
        tx.set(doc, "/settings/lighting", Node::object())?;
        tx.set(doc, "/settings/lighting/sun_lux", 1000u32)
    })
    .expect("edit");
    assert!(m.is_dirty(doc).unwrap());
    m.save(doc).expect("save");

    let saved = MapSource::load(&file).expect("the cooker reads it");
    assert_eq!(saved.settings.clear_color[0], 0.2);
    assert_eq!(
        saved.settings.lighting.as_ref().and_then(|l| l.sun_lux),
        Some(1000.0)
    );
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        text,
        saved.to_canonical_json(),
        "saved as the cooker writes"
    );
    assert!(text.contains("\"clear_color\": [\n      0.2,"), "{text}");

    // The cooker's rules hold in the editor: out of range, a wrong type, an unknown field.
    for (path, value) in [
        ("/settings/clear_color/1", Node::from(1.5f32)),
        ("/settings/clear_color/1", Node::from("red")),
        ("/settings/brightness", Node::from(1u32)),
        ("/name", Node::from("NotTheFileName")),
    ] {
        let e = m
            .transact("Break", |tx| tx.set(doc, path, value.clone()))
            .expect_err(path);
        assert!(matches!(e, EditError::Invalid { .. }), "{path}: {e}");
    }
    assert!(
        !m.is_dirty(doc).unwrap(),
        "rejected edits left nothing behind"
    );

    m.undo().expect("undo");
    assert!(m.is_dirty(doc).unwrap());
    assert_eq!(
        m.text(doc).unwrap(),
        std::fs::read_to_string(content().join("Maps/Boot.fmap")).unwrap(),
        "undone back to the original text"
    );
}

#[test]
fn a_map_survives_a_crash_through_autosave_and_reloads_from_disk() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("Boot.fmap");
    let saves = dir.path().join("Autosave");
    std::fs::copy(content().join("Maps/Boot.fmap"), &file).expect("copy");
    let original = std::fs::read_to_string(&file).unwrap();

    let mut m = model();
    let doc = m.open(&file).expect("open");
    m.transact("Tint", |tx| tx.set(doc, "/settings/clear_color/2", 0.75f32))
        .unwrap();
    assert_eq!(m.autosave(&saves).unwrap(), 1);
    let edited = m.text(doc).unwrap();
    drop(m);

    let found = fe_editor_model::recoverable(&saves).unwrap();
    assert_eq!(found.len(), 1);
    let mut m = model();
    let doc = m.recover(&found[0]).expect("recover");
    assert_eq!(m.text(doc).unwrap(), edited);
    m.save(doc).unwrap();
    let saved = MapSource::load(&file).expect("the cooker reads it");
    assert_eq!(saved.settings.clear_color[2], 0.75);

    // The file is put back by another tool (a revert in source control): reloaded as an
    // undoable edit, which the cooker's rules check like any other.
    std::fs::write(&file, &original).unwrap();
    assert!(m.disk_change(doc).unwrap().is_some());
    m.reload(doc).expect("reload");
    assert_eq!(m.text(doc).unwrap(), original);
    assert!(!m.is_dirty(doc).unwrap());
    m.undo().unwrap();
    assert_eq!(m.text(doc).unwrap(), edited);
}

#[test]
fn an_older_map_opens_upgraded_and_dirty_and_saves_as_the_current_version() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("Meshes.fmap");
    // A version 1 map: placement rotations were quaternions.
    let current = std::fs::read_to_string(content().join("Maps/Meshes.fmap")).expect("read");
    let v1 = current
        .replace("\"schema_version\": 2,", "\"schema_version\": 1,")
        .replace(
            "\"rotation\": [\n          0.0,\n          0.0,\n          0.0\n        ]",
            "\"rotation\": [\n          0.0,\n          0.0,\n          0.0,\n          1.0\n        ]",
        );
    assert_ne!(v1, current, "the fixture changed shape");
    std::fs::write(&file, &v1).expect("write");

    let mut m = model();
    let doc = m.open(&file).expect("an older version opens");
    assert!(m.is_dirty(doc).unwrap(), "upgraded: differs from the file");
    let version = m
        .get(doc, "/schema_version")
        .unwrap()
        .and_then(|n| n.as_u64());
    assert_eq!(
        version,
        Some(u64::from(fe_cook::map_source::SCHEMA_VERSION))
    );
    m.save(doc).expect("save");
    assert!(!m.is_dirty(doc).unwrap());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), current);

    // Reloading a file that went back to version 1 leaves the document dirty again.
    std::fs::write(&file, &v1).expect("write");
    m.reload(doc).expect("reload");
    assert!(m.is_dirty(doc).unwrap());
}
