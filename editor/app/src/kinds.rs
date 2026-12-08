//! The editor's document kinds: every intermediate format the cooker reads, parsed into the
//! cooker's own source type and checked by its own validation, so the editor never holds or
//! saves a file the cooker would reject.

use std::path::Path;
use std::sync::Arc;

use fe_cook::imported::{
    MATERIAL_EXTENSION, MATERIAL_FORMAT, MATERIAL_INSTANCE_EXTENSION, MATERIAL_INSTANCE_FORMAT,
    MESH_EXTENSION, MESH_FORMAT, MaterialInstanceSource, MaterialSource, MeshSource,
    SCENE_EXTENSION, SCENE_FORMAT, SceneSource, TEXTURE_EXTENSION, TEXTURE_FORMAT, TextureSource,
};
use fe_cook::{
    FONT_SOURCE_EXTENSION, FontSource, MapSource, SHADER_SOURCE_EXTENSION, ShaderSource,
};
use fe_editor_model::{EditorModel, TypedKind};

/// A model with a kind for each format in `fe_cook::schema::formats()`.
pub fn editor_model() -> EditorModel {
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
    m.register_kind(Arc::new(TypedKind::<MaterialInstanceSource>::new(
        MATERIAL_INSTANCE_EXTENSION,
        MATERIAL_INSTANCE_FORMAT,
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
    m.register_kind(Arc::new(TypedKind::<FontSource>::new(
        FONT_SOURCE_EXTENSION,
        fe_cook::font_source::FORMAT,
        |s, file| s.validate(file).map_err(|e| e.to_string()),
    )));
    m.register_kind(Arc::new(TypedKind::<ShaderSource>::new(
        SHADER_SOURCE_EXTENSION,
        fe_cook::shader_source::FORMAT,
        |s, file| s.validate(file).map_err(|e| e.to_string()),
    )));
    m
}

/// Copies the files under `from` that `model` can open, and the import manifests that say
/// which of them an import made (`.fimport`), into `to`, keeping the folders. Returns how
/// many assets it copied (the manifests not counted).
pub fn copy_assets(model: &EditorModel, from: &Path, to: &Path) -> std::io::Result<usize> {
    let mut copied = 0;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copied += copy_assets(model, &path, &target)?;
        } else if model.can_open(&path) {
            std::fs::create_dir_all(to)?;
            std::fs::copy(&path, &target)?;
            copied += 1;
        } else if path.extension().is_some_and(|e| e == "fimport") {
            std::fs::create_dir_all(to)?;
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use fe_editor_ipc::{Reply, ServerMessage, Session};

    use super::*;

    fn repo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn every_format_the_cooker_reads_has_a_kind() {
        let m = editor_model();
        for f in fe_cook::schema::formats() {
            assert!(
                m.can_open(Path::new(&format!("x.{}", f.extension))),
                "{}",
                f.extension
            );
        }
        assert!(!m.can_open(Path::new("x.png")));
    }

    #[test]
    fn engine_fonts_and_shaders_open_byte_identical() {
        let mut m = editor_model();
        let content = repo().join("engine/content");
        let mut opened = 0;
        let mut stack = vec![content];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if m.can_open(&path) {
                    let doc = m
                        .open(&path)
                        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                    assert_eq!(
                        m.text(doc).unwrap(),
                        std::fs::read_to_string(&path).unwrap()
                    );
                    opened += 1;
                }
            }
        }
        assert!(opened >= 2, "only {opened} engine assets");
    }

    #[test]
    fn the_sample_game_lists_and_opens_through_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = editor_model();
        let source = repo().join("projects/SampleGame/Content");
        let copied = copy_assets(&m, &source, dir.path()).unwrap();
        assert!(copied >= 90, "only {copied} assets");
        let mut s = Session::with_content(dir.path());
        let mut send = |m: &mut EditorModel, request: serde_json::Value| {
            let text = serde_json::json!({"id": 1, "request": request}).to_string();
            let out = s.handle_text(m, &text);
            serde_json::from_str::<ServerMessage>(out.last().unwrap()).unwrap()
        };
        send(
            &mut m,
            serde_json::json!({"type": "hello", "protocol": fe_editor_ipc::PROTOCOL_VERSION}),
        );
        let ServerMessage::Reply {
            reply: Reply::Files { files, .. },
            ..
        } = send(&mut m, serde_json::json!({"type": "files"}))
        else {
            panic!("no files");
        };
        assert_eq!(files.len(), copied);
        let boot = files.iter().find(|f| f.name == "Maps/Boot.fmap").unwrap();
        let reply = send(
            &mut m,
            serde_json::json!({"type": "open", "file": boot.path}),
        );
        assert!(
            matches!(
                reply,
                ServerMessage::Reply {
                    reply: Reply::Doc { .. },
                    ..
                }
            ),
            "{reply:?}"
        );
    }
}
