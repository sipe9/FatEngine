//! A registry as JSON: the property schemas the editor inspector reads at runtime (field
//! order, docs, hints, enum variants), keyed by type name, with the root type of each asset
//! format.
//!
//! ```json
//! {
//!   "format": "fe.reflect_schema", "version": 1,
//!   "roots": {"fe.map": "MapSource"},
//!   "types": {
//!     "FogSource": {"kind": "struct", "doc": "...", "closed": true, "fields": [
//!       {"name": "density", "type": {"kind": "float", "bits": 32}, "optional": false,
//!        "doc": "...", "hints": {"min": 0.0, "max": 1.0}}]},
//!     "AlphaMode": {"kind": "enum", "tagging": {"kind": "external"}, "variants": [
//!       {"name": "opaque", "doc": "", "kind": "unit"}]}
//!   }
//! }
//! ```
//!
//! A type reference is `{"kind": ...}`: `bool`, `int` (`signed`, `bits`), `float` (`bits`),
//! `string` (`format`), `asset_ref` (`asset`), `option` / `list` (`of`), `array` (`of`,
//! `len`), `map` (`key`, `value`), `json` (any value), or `named` (`name`, a key of
//! `types`).

use serde_json::{Map, Value, json};

use crate::{Field, Hints, Named, Registry, Tagging, Type, VariantKind};

/// The schema document's `format`.
pub const FORMAT: &str = "fe.reflect_schema";
/// Its version; bumped when its shape changes.
pub const VERSION: u32 = 1;

/// The registry's schema document.
pub fn to_json(registry: &Registry) -> Value {
    let roots: Map<String, Value> = registry
        .roots()
        .map(|(key, ty)| (key.to_owned(), Value::from(ty.name().unwrap_or(""))))
        .collect();
    let types: Map<String, Value> = registry
        .types()
        .map(|named| (named.name().to_owned(), named_json(named)))
        .collect();
    json!({
        "format": FORMAT,
        "version": VERSION,
        "roots": roots,
        "types": types,
    })
}

/// The schema document as canonical text (pretty, with a final newline).
pub fn to_text(registry: &Registry) -> String {
    serde_json::to_string_pretty(&to_json(registry)).expect("a schema serializes") + "\n"
}

fn named_json(named: Named) -> Value {
    match named {
        Named::Struct(s) => json!({
            "kind": "struct",
            "doc": s.doc,
            "closed": s.closed,
            "fields": fields_json(s.fields),
        }),
        Named::Enum(e) => {
            let tagging = match e.tagging {
                Tagging::External => json!({"kind": "external"}),
                Tagging::Internal { tag } => json!({"kind": "internal", "tag": tag}),
                Tagging::Adjacent { tag, content } => {
                    json!({"kind": "adjacent", "tag": tag, "content": content})
                }
                Tagging::Untagged => json!({"kind": "untagged"}),
            };
            let variants: Vec<Value> = e
                .variants
                .iter()
                .map(|v| {
                    let mut out = json!({"name": v.name, "doc": v.doc});
                    let o = out.as_object_mut().expect("an object");
                    match v.kind {
                        VariantKind::Unit => {
                            o.insert("kind".into(), "unit".into());
                        }
                        VariantKind::Newtype(inner) => {
                            o.insert("kind".into(), "newtype".into());
                            o.insert("type".into(), type_json(inner()));
                        }
                        VariantKind::Struct(fields) => {
                            o.insert("kind".into(), "struct".into());
                            o.insert("fields".into(), fields_json(fields));
                        }
                    }
                    out
                })
                .collect();
            json!({
                "kind": "enum",
                "doc": e.doc,
                "tagging": tagging,
                "closed": e.closed,
                "variants": variants,
            })
        }
    }
}

fn fields_json(fields: &[Field]) -> Value {
    fields
        .iter()
        .map(|f| {
            let mut out = json!({
                "name": f.name,
                "type": type_json(f.ty()),
                "optional": f.optional(),
                "doc": f.doc,
            });
            if !f.hints.is_empty() {
                out.as_object_mut()
                    .expect("an object")
                    .insert("hints".into(), hints_json(&f.hints));
            }
            // What serde fills in when the field is missing (an `Option`'s `None` is implied).
            if let Some(value) = f.default_value.map(|d| d()).filter(|v| !v.is_null()) {
                out.as_object_mut()
                    .expect("an object")
                    .insert("default".into(), value);
            }
            out
        })
        .collect()
}

fn hints_json(h: &Hints) -> Value {
    let mut out = Map::new();
    let mut put = |key: &str, v: Option<Value>| {
        if let Some(v) = v {
            out.insert(key.to_owned(), v);
        }
    };
    put("min", h.min.map(Value::from));
    put("max", h.max.map(Value::from));
    put("step", h.step.map(Value::from));
    put("unit", h.unit.map(Value::from));
    put("widget", h.widget.map(Value::from));
    put("category", h.category.map(Value::from));
    Value::Object(out)
}

/// A type reference.
pub fn type_json(ty: Type) -> Value {
    match ty {
        Type::Bool => json!({"kind": "bool"}),
        Type::Int { signed, bits } => json!({"kind": "int", "signed": signed, "bits": bits}),
        Type::Float { bits } => json!({"kind": "float", "bits": bits}),
        Type::String { format: Some(f) } => json!({"kind": "string", "format": f}),
        Type::String { format: None } => json!({"kind": "string"}),
        Type::AssetRef { kind } => json!({"kind": "asset_ref", "asset": kind}),
        Type::Option(inner) => json!({"kind": "option", "of": type_json(inner())}),
        Type::List(inner) => json!({"kind": "list", "of": type_json(inner())}),
        Type::Array(inner, len) => json!({"kind": "array", "of": type_json(inner()), "len": len}),
        Type::Map { key, value } => {
            json!({"kind": "map", "key": type_json(key()), "value": type_json(value())})
        }
        Type::Struct(s) => json!({"kind": "named", "name": s.name}),
        Type::Enum(e) => json!({"kind": "named", "name": e.name}),
        Type::Json => json!({"kind": "json"}),
    }
}
