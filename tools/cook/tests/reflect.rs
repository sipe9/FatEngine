//! The intermediate formats' descriptions (D-029) against serde, the content and the cooker:
//!
//! - serde accepts the minimal and maximal values of every format, and writes nothing the
//!   description doesn't name;
//! - every intermediate asset in SampleGame and the engine content fits its description;
//! - every hint range is the cooker's: each ranged number in the content, pushed just past
//!   its range, is rejected by the cooker's validation;
//! - the generated TypeScript and schema in `editor/schema/` are up to date.

use std::fmt::Debug;
use std::path::{Path, PathBuf};

use fe_cook::imported::{
    MaterialInstanceSource, MaterialSource, MeshSource, SceneSource, TextureSource,
};
use fe_cook::schema::{GENERATED_HEADER, format_for_extension, formats, registry};
use fe_cook::{FontSource, MapSource, ShaderSource};
use fe_reflect::{Hints, Reflect, Type, check, check_strict, maximal, minimal};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn agrees<T: Reflect + Serialize + DeserializeOwned + Debug>() {
    let ty = T::reflect();
    for (what, value) in [("minimal", minimal(ty)), ("maximal", maximal(ty))] {
        let parsed: T = serde_json::from_value(value.clone())
            .unwrap_or_else(|e| panic!("serde rejects the {what} {value}: {e}"));
        let written = serde_json::to_value(&parsed).expect("serialize");
        check_strict(ty, &written)
            .unwrap_or_else(|p| panic!("serde wrote {written} for the {what} value: {p:?}"));
        check(ty, &value).unwrap_or_else(|p| panic!("the {what} value fails its check: {p:?}"));
    }
}

#[test]
fn every_format_agrees_with_serde() {
    agrees::<MapSource>();
    agrees::<MeshSource>();
    agrees::<MaterialSource>();
    agrees::<MaterialInstanceSource>();
    agrees::<TextureSource>();
    agrees::<SceneSource>();
    agrees::<FontSource>();
    agrees::<ShaderSource>();
}

/// Every intermediate asset of SampleGame and the engine content, with its format.
fn assets() -> Vec<(PathBuf, fe_cook::schema::Format)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("content dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(&repo().join("projects/SampleGame/Content"), &mut files);
    walk(&repo().join("engine/content"), &mut files);
    files.sort();
    files
        .into_iter()
        .filter_map(|file| {
            let ext = file.extension()?.to_str()?;
            Some((file.clone(), format_for_extension(ext)?))
        })
        .collect()
}

fn read(file: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(file).expect("read")).expect("json")
}

#[test]
fn every_intermediate_asset_fits_its_description() {
    let assets = assets();
    for (file, format) in &assets {
        let value = read(file);
        assert_eq!(value["format"], format.format, "{}", file.display());
        check_strict(format.ty, &value).unwrap_or_else(|problems| {
            panic!("{}: {problems:#?}", file.display());
        });
    }
    for f in formats() {
        assert!(
            assets.iter().any(|(_, a)| a.format == f.format),
            "no {} assets",
            f.format
        );
    }
    assert!(assets.len() >= 100, "only {} assets", assets.len());
}

/// What the cooker says about an asset's JSON.
fn cooker(file: &Path, value: &Value) -> Result<(), String> {
    fn typed<T: DeserializeOwned>(value: &Value) -> Result<T, String> {
        serde_json::from_value(value.clone()).map_err(|e| e.to_string())
    }
    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
    match ext {
        "fmap" => typed::<MapSource>(value)?
            .to_asset(file)
            .map(|_| ())
            .map_err(|e| e.to_string()),
        "fmesh" => typed::<MeshSource>(value)?.validate(),
        "fmat" => typed::<MaterialSource>(value)?.validate(),
        "fmi" => typed::<MaterialInstanceSource>(value)?.validate(),
        "ftex" => typed::<TextureSource>(value)?.validate(),
        "fscene" => typed::<SceneSource>(value)?.validate(),
        "ffont" => typed::<FontSource>(value)?
            .validate(file)
            .map_err(|e| e.to_string()),
        "fshader" => typed::<ShaderSource>(value)?
            .validate(file)
            .map_err(|e| e.to_string()),
        other => Err(format!("no cooker for .{other}")),
    }
}

/// A number with a hint range, at a JSON Pointer.
struct Ranged {
    path: String,
    /// The field's description path (`/settings/lighting/sun_lux`, indices as `*`).
    field: String,
    hints: Hints,
    integer: bool,
}

fn ranged(ty: Type, v: &Value, path: &str, field: &str, hints: &Hints, out: &mut Vec<Ranged>) {
    let mut items = |inner: Type, items: &[Value]| {
        for (i, item) in items.iter().enumerate() {
            ranged(
                inner,
                item,
                &format!("{path}/{i}"),
                &format!("{field}/*"),
                hints,
                out,
            );
        }
    };
    match ty {
        Type::Int { .. } | Type::Float { .. } if hints.min.is_some() || hints.max.is_some() => {
            out.push(Ranged {
                path: path.to_owned(),
                field: field.to_owned(),
                hints: *hints,
                integer: matches!(ty, Type::Int { .. }),
            });
        }
        Type::Option(inner) if !v.is_null() => ranged(inner(), v, path, field, hints, out),
        Type::List(inner) | Type::Array(inner, _) => items(inner(), v.as_array().expect("array")),
        Type::Map { value, .. } => {
            for (k, item) in v.as_object().expect("object") {
                ranged(
                    value(),
                    item,
                    &format!("{path}/{k}"),
                    &format!("{field}/*"),
                    hints,
                    out,
                );
            }
        }
        Type::Struct(s) => {
            for f in s.fields {
                if let Some(item) = v.get(f.name) {
                    let p = format!("{path}/{}", f.name);
                    let fp = format!("{field}/{}", f.name);
                    ranged(f.ty(), item, &p, &fp, &f.hints, out);
                }
            }
        }
        _ => {}
    }
}

#[test]
fn hint_ranges_are_the_cookers() {
    let mut fields = std::collections::BTreeSet::new();
    let mut probes = 0;
    for (file, format) in assets() {
        let value = read(&file);
        cooker(&file, &value).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        let mut numbers = Vec::new();
        ranged(format.ty, &value, "", "", &Hints::NONE, &mut numbers);
        for n in numbers {
            let outside = |bound: f64, up: bool| {
                let step = if n.integer {
                    1.0
                } else {
                    (bound.abs() * 1e-3).max(1e-3)
                };
                if up { bound + step } else { bound - step }
            };
            for past in [
                n.hints.max.map(|m| outside(m, true)),
                n.hints.min.map(|m| outside(m, false)),
            ]
            .into_iter()
            .flatten()
            {
                let mut probe = value.clone();
                *probe.pointer_mut(&n.path).expect("present") = serde_json::json!(past);
                assert!(
                    cooker(&file, &probe).is_err(),
                    "{}: the cooker accepts {} = {past}, outside the hint range {:?}..{:?}",
                    file.display(),
                    n.path,
                    n.hints.min,
                    n.hints.max
                );
                probes += 1;
            }
            fields.insert(format!("{}{}", format.format, n.field));
        }
    }
    eprintln!(
        "{probes} probes over {} ranged fields: {fields:?}",
        fields.len()
    );
    // The content exercises most of the ranged fields (the rest are checked by their
    // descriptions alone).
    assert!(
        fields.len() >= 20,
        "only {} ranged fields: {fields:#?}",
        fields.len()
    );
    assert!(probes >= 100, "only {probes} probes");
}

#[test]
fn generated_typescript_and_schema_are_up_to_date() {
    let registry = registry();
    let dir = repo().join("editor/schema");
    let generated = [
        (
            dir.join("assets.d.ts"),
            fe_reflect::typescript::generate(&registry, GENERATED_HEADER),
        ),
        (
            dir.join("assets.schema.json"),
            fe_reflect::schema::to_text(&registry),
        ),
    ];
    let update = std::env::var_os("FE_UPDATE_SCHEMA").is_some();
    for (file, text) in generated {
        if update {
            std::fs::create_dir_all(&dir).expect("dir");
            std::fs::write(&file, &text).expect("write");
            continue;
        }
        let current = std::fs::read_to_string(&file)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert!(
            current == text,
            "{} is stale: run `FE_UPDATE_SCHEMA=1 cargo test -p fe_cook --test reflect`",
            file.display()
        );
    }
}
