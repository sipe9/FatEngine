//! TypeScript declarations of a registry's types, for the editor UI: an interface per struct,
//! a union per enum, doc comments and hints as JSDoc, and `AssetFormats` mapping each root
//! key (asset format) to its type, and `JsonValue` when a type holds any JSON. The output is
//! deterministic, so a checked-in copy can be tested for staleness.

use std::fmt::Write as _;

use crate::{EnumInfo, Field, Hints, Named, Registry, StructInfo, Tagging, Type, VariantKind};

/// The declarations, after a `//` comment of `header` (where they come from, how to
/// regenerate them).
pub fn generate(registry: &Registry, header: &str) -> String {
    let mut out = String::new();
    for line in header.lines() {
        writeln!(out, "// {line}").unwrap();
    }
    out.push('\n');
    let json = registry.types().any(holds_json) || registry.roots().any(|(_, t)| reaches_json(t));
    if json {
        out.push_str(JSON_VALUE);
    }
    let roots: Vec<_> = registry.roots().collect();
    if !roots.is_empty() {
        if json {
            out.push('\n');
        }
        out.push_str(
            "/** The root type of each asset format. */\nexport interface AssetFormats {\n",
        );
        for (key, ty) in roots {
            writeln!(out, "  {}: {};", property(key), ts_type(ty)).unwrap();
        }
        out.push_str("}\n");
    }
    for named in registry.types() {
        out.push('\n');
        match named {
            Named::Struct(s) => structure(&mut out, s),
            Named::Enum(e) => enumeration(&mut out, e),
        }
    }
    out
}

/// The declaration of [`Type::Json`]'s TypeScript type.
const JSON_VALUE: &str = "/** Any JSON value. */
export type JsonValue = null | boolean | number | string | JsonValue[] | { [key: string]: JsonValue };
";

/// A named type has a field or variant of any JSON (the named types it holds are in the
/// registry too, so they are looked at on their own).
fn holds_json(named: Named) -> bool {
    match named {
        Named::Struct(s) => s.fields.iter().any(|f| reaches_json(f.ty())),
        Named::Enum(e) => e.variants.iter().any(|v| match v.kind {
            VariantKind::Unit => false,
            VariantKind::Newtype(t) => reaches_json(t()),
            VariantKind::Struct(fields) => fields.iter().any(|f| reaches_json(f.ty())),
        }),
    }
}

/// `ty` is any JSON, or a container of it (not looking into named types).
fn reaches_json(ty: Type) -> bool {
    match ty {
        Type::Json => true,
        Type::Option(inner) | Type::List(inner) | Type::Array(inner, _) => reaches_json(inner()),
        Type::Map { key, value } => reaches_json(key()) || reaches_json(value()),
        _ => false,
    }
}

fn structure(out: &mut String, s: &StructInfo) {
    jsdoc(out, "", s.doc, &[]);
    writeln!(out, "export interface {} {{", s.name).unwrap();
    for field in s.fields {
        jsdoc(out, "  ", field.doc, &field_tags(field));
        writeln!(out, "  {};", field_text(field)).unwrap();
    }
    out.push_str("}\n");
}

fn enumeration(out: &mut String, e: &EnumInfo) {
    let mut doc = e.doc.to_owned();
    if e.variants.iter().any(|v| !v.doc.is_empty()) {
        if !doc.is_empty() {
            doc.push_str("\n\n");
        }
        for v in e.variants {
            if v.doc.is_empty() {
                writeln!(doc, "- `{}`", v.name).unwrap();
            } else {
                writeln!(doc, "- `{}`: {}", v.name, v.doc.replace('\n', " ")).unwrap();
            }
        }
    }
    jsdoc(out, "", doc.trim_end(), &[]);
    let members: Vec<String> = e.variants.iter().map(|v| variant(e, v)).collect();
    if members.is_empty() {
        writeln!(out, "export type {} = never;", e.name).unwrap();
    } else if members.iter().map(String::len).sum::<usize>() < 70 {
        writeln!(out, "export type {} = {};", e.name, members.join(" | ")).unwrap();
    } else {
        writeln!(out, "export type {} =", e.name).unwrap();
        for (i, m) in members.iter().enumerate() {
            let end = if i + 1 == members.len() { ";" } else { "" };
            writeln!(out, "  | {m}{end}").unwrap();
        }
    }
}

fn variant(e: &EnumInfo, v: &crate::Variant) -> String {
    let name = quote(v.name);
    let inline = |fields: &[Field]| fields.iter().map(field_text).collect::<Vec<_>>().join("; ");
    match (e.tagging, &v.kind) {
        (Tagging::External, VariantKind::Unit) => name,
        (Tagging::External, VariantKind::Newtype(t)) => {
            format!("{{ {}: {} }}", property(v.name), ts_type(t()))
        }
        (Tagging::External, VariantKind::Struct(f)) => {
            format!("{{ {}: {{ {} }} }}", property(v.name), inline(f))
        }
        (Tagging::Internal { tag }, VariantKind::Unit)
        | (Tagging::Adjacent { tag, .. }, VariantKind::Unit) => {
            format!("{{ {}: {name} }}", property(tag))
        }
        (Tagging::Internal { tag }, VariantKind::Struct(f)) => {
            let fields = inline(f);
            let sep = if fields.is_empty() { "" } else { "; " };
            format!("{{ {}: {name}{sep}{fields} }}", property(tag))
        }
        (Tagging::Internal { tag }, VariantKind::Newtype(t)) => {
            format!("({{ {}: {name} }} & {})", property(tag), ts_type(t()))
        }
        (Tagging::Adjacent { tag, content }, VariantKind::Newtype(t)) => format!(
            "{{ {}: {name}; {}: {} }}",
            property(tag),
            property(content),
            ts_type(t())
        ),
        (Tagging::Adjacent { tag, content }, VariantKind::Struct(f)) => format!(
            "{{ {}: {name}; {}: {{ {} }} }}",
            property(tag),
            property(content),
            inline(f)
        ),
        (Tagging::Untagged, VariantKind::Unit) => "null".to_owned(),
        (Tagging::Untagged, VariantKind::Newtype(t)) => ts_type(t()),
        (Tagging::Untagged, VariantKind::Struct(f)) => format!("{{ {} }}", inline(f)),
    }
}

/// `name?: type` (optional when it may be absent from the JSON).
fn field_text(field: &Field) -> String {
    let optional = if field.optional() { "?" } else { "" };
    format!(
        "{}{optional}: {}",
        property(field.name),
        ts_type(field.ty())
    )
}

/// The TypeScript form of a type.
pub fn ts_type(ty: Type) -> String {
    match ty {
        Type::Bool => "boolean".to_owned(),
        Type::Int { .. } | Type::Float { .. } => "number".to_owned(),
        Type::String { .. } | Type::AssetRef { .. } => "string".to_owned(),
        Type::Option(inner) => format!("{} | null", ts_type(inner())),
        Type::List(inner) => array_of(inner()),
        Type::Array(inner, len) if len <= 16 => {
            let item = ts_type(inner());
            format!("[{}]", vec![item; len].join(", "))
        }
        Type::Array(inner, _) => array_of(inner()),
        Type::Map { key, value } => match key() {
            Type::Enum(e) => format!("Partial<Record<{}, {}>>", e.name, ts_type(value())),
            _ => format!("Record<string, {}>", ts_type(value())),
        },
        Type::Struct(s) => s.name.to_owned(),
        Type::Enum(e) => e.name.to_owned(),
        Type::Json => "JsonValue".to_owned(),
    }
}

fn array_of(inner: Type) -> String {
    let item = ts_type(inner);
    if item.contains(' ') {
        format!("({item})[]")
    } else {
        format!("{item}[]")
    }
}

/// JSDoc tags for a field: its hints, and what its (innermost) type says that `number` or
/// `string` does not.
fn field_tags(field: &Field) -> Vec<String> {
    let mut tags = hint_tags(&field.hints);
    let mut ty = field.ty();
    while let Type::Option(inner) | Type::List(inner) | Type::Array(inner, _) = ty {
        ty = inner();
    }
    match ty {
        Type::Int { signed, bits: 64 } => {
            tags.push(format!("@format {}64", if signed { "i" } else { "u" }));
        }
        Type::String { format: Some(f) } => tags.push(format!("@format {f}")),
        Type::AssetRef { kind } => tags.push(format!("@asset {kind}")),
        _ => {}
    }
    if let Some(value) = field.default_value.map(|d| d()).filter(|v| !v.is_null()) {
        tags.push(format!("@default {value}"));
    }
    tags
}

fn hint_tags(h: &Hints) -> Vec<String> {
    let mut tags = Vec::new();
    if let Some(v) = h.min {
        tags.push(format!("@minimum {v}"));
    }
    if let Some(v) = h.max {
        tags.push(format!("@maximum {v}"));
    }
    if let Some(v) = h.step {
        tags.push(format!("@step {v}"));
    }
    for (tag, v) in [
        ("unit", h.unit),
        ("widget", h.widget),
        ("category", h.category),
    ] {
        if let Some(v) = v {
            tags.push(format!("@{tag} {v}"));
        }
    }
    tags
}

fn jsdoc(out: &mut String, indent: &str, doc: &str, tags: &[String]) {
    let doc = doc.replace("*/", "*\\/");
    let mut lines: Vec<&str> = if doc.is_empty() {
        Vec::new()
    } else {
        doc.lines().collect()
    };
    if !lines.is_empty() && !tags.is_empty() {
        lines.push("");
    }
    lines.extend(tags.iter().map(String::as_str));
    match lines.as_slice() {
        [] => {}
        [one] => writeln!(out, "{indent}/** {one} */").unwrap(),
        many => {
            writeln!(out, "{indent}/**").unwrap();
            for line in many {
                if line.is_empty() {
                    writeln!(out, "{indent} *").unwrap();
                } else {
                    writeln!(out, "{indent} * {line}").unwrap();
                }
            }
            writeln!(out, "{indent} */").unwrap();
        }
    }
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).expect("a string serializes")
}

/// A property name, quoted unless it is an identifier.
fn property(name: &str) -> String {
    let mut chars = name.chars();
    let identifier = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if identifier {
        name.to_owned()
    } else {
        quote(name)
    }
}
