//! JSON against a description: [`check`] reports where a value does not fit its type (wrong
//! kinds, missing required fields, unknown fields of closed structs, numbers outside their
//! hints' range), and [`minimal`] / [`maximal`] build values with the fewest and the most
//! fields, which tests feed to serde to prove a description matches its type.

use std::fmt;

use serde_json::{Map, Value};

use crate::{EnumInfo, Field, Hints, Tagging, Type, VariantKind};

/// Where a value does not fit its type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// JSON Pointer of the value (`""`: the root).
    pub path: String,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            write!(f, "at the root: {}", self.message)
        } else {
            write!(f, "at '{}': {}", self.path, self.message)
        }
    }
}

/// Checks `value` against `ty`; every problem found, if any.
pub fn check(ty: Type, value: &Value) -> Result<(), Vec<Problem>> {
    run(ty, value, false)
}

/// As [`check`], but every struct is closed: a field the description does not have is a
/// problem even where serde would ignore it (tests use this to prove a description names
/// everything serde writes).
pub fn check_strict(ty: Type, value: &Value) -> Result<(), Vec<Problem>> {
    run(ty, value, true)
}

fn run(ty: Type, value: &Value, strict: bool) -> Result<(), Vec<Problem>> {
    let mut c = Checker {
        strict,
        path: Vec::new(),
        problems: Vec::new(),
    };
    c.value(ty, value, &Hints::NONE);
    if c.problems.is_empty() {
        Ok(())
    } else {
        Err(c.problems)
    }
}

struct Checker {
    strict: bool,
    path: Vec<String>,
    problems: Vec<Problem>,
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn pointer(path: &[String]) -> String {
    path.iter()
        .map(|t| format!("/{}", t.replace('~', "~0").replace('/', "~1")))
        .collect()
}

impl Checker {
    fn fail(&mut self, message: impl Into<String>) {
        self.problems.push(Problem {
            path: pointer(&self.path),
            message: message.into(),
        });
    }

    fn child(&mut self, token: impl Into<String>, check: impl FnOnce(&mut Checker)) {
        self.path.push(token.into());
        check(self);
        self.path.pop();
    }

    /// `n` against the hint range; an `f32` compares as `f32` (as the code reading it does:
    /// 0.99 widened from `f32` is above 0.99 in `f64`).
    fn range(&mut self, n: f64, hints: &Hints, f32_value: bool) {
        let outside = |n: f64, bound: f64, below: bool| {
            let (n, bound) = if f32_value {
                (f64::from(n as f32), f64::from(bound as f32))
            } else {
                (n, bound)
            };
            if below { n < bound } else { n > bound }
        };
        if hints.min.is_some_and(|min| outside(n, min, true))
            || hints.max.is_some_and(|max| outside(n, max, false))
        {
            let bound = |b: Option<f64>| b.map_or_else(|| "…".to_owned(), |b| b.to_string());
            self.fail(format!(
                "{n} is outside {} to {}",
                bound(hints.min),
                bound(hints.max)
            ));
        }
    }

    fn value(&mut self, ty: Type, v: &Value, hints: &Hints) {
        match ty {
            Type::Bool => {
                if !v.is_boolean() {
                    self.fail(format!("expected a boolean, found {}", kind(v)));
                }
            }
            Type::Int { signed, bits } => {
                let fits = match (v.as_u64(), v.as_i64()) {
                    _ if !v.is_number() => {
                        return self.fail(format!("expected an integer, found {}", kind(v)));
                    }
                    (Some(u), _) if !signed => bits >= 64 || u < 1u64 << bits,
                    (_, Some(i)) if signed => {
                        bits >= 64 || (-(1i64 << (bits - 1))..1i64 << (bits - 1)).contains(&i)
                    }
                    (None, None) => {
                        return self.fail(format!("expected an integer, found {v}"));
                    }
                    _ => false,
                };
                if !fits {
                    let sign = if signed { "i" } else { "u" };
                    return self.fail(format!("{v} does not fit in {sign}{bits}"));
                }
                self.range(v.as_f64().expect("a number"), hints, false);
            }
            Type::Float { bits } => match v.as_f64() {
                Some(n) if bits == 32 && n.abs() > f64::from(f32::MAX) => {
                    self.fail(format!("{n} does not fit in f32"));
                }
                Some(n) => self.range(n, hints, bits == 32),
                None => self.fail(format!("expected a number, found {}", kind(v))),
            },
            Type::String { format } => match v.as_str() {
                Some(s) => self.format(format, s),
                None => self.fail(format!("expected a string, found {}", kind(v))),
            },
            Type::AssetRef { kind: asset } => match v.as_str() {
                Some(s) => self.format(Some("guid"), s),
                None => self.fail(format!(
                    "expected a {asset} reference (a GUID string), found {}",
                    kind(v)
                )),
            },
            Type::Option(inner) => {
                if !v.is_null() {
                    self.value(inner(), v, hints);
                }
            }
            Type::List(inner) => match v.as_array() {
                Some(items) => {
                    let inner = inner();
                    for (i, item) in items.iter().enumerate() {
                        self.child(i.to_string(), |c| c.value(inner, item, hints));
                    }
                }
                None => self.fail(format!("expected an array, found {}", kind(v))),
            },
            Type::Array(inner, len) => match v.as_array() {
                Some(items) if items.len() == len => {
                    let inner = inner();
                    for (i, item) in items.iter().enumerate() {
                        self.child(i.to_string(), |c| c.value(inner, item, hints));
                    }
                }
                Some(items) => self.fail(format!("expected {len} elements, found {}", items.len())),
                None => self.fail(format!("expected an array, found {}", kind(v))),
            },
            Type::Map { key, value } => match v.as_object() {
                Some(object) => {
                    let (key, value) = (key(), value());
                    for (k, item) in object {
                        self.child(k.clone(), |c| {
                            c.key(key, k);
                            c.value(value, item, hints);
                        });
                    }
                }
                None => self.fail(format!("expected an object, found {}", kind(v))),
            },
            Type::Struct(info) => match v.as_object() {
                Some(object) => self.fields(info.fields, info.closed, object, None),
                None => self.fail(format!(
                    "expected an object ({}), found {}",
                    info.name,
                    kind(v)
                )),
            },
            Type::Enum(info) => self.variant(info, v),
            Type::Json => {}
        }
    }

    fn format(&mut self, format: Option<&str>, s: &str) {
        let ok = match format {
            Some("guid") => is_guid(s),
            Some("blake3") => {
                s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            }
            _ => true,
        };
        if !ok {
            self.fail(format!(
                "'{s}' is not a {}",
                format.expect("only formats can fail")
            ));
        }
    }

    fn key(&mut self, key: Type, k: &str) {
        match key {
            Type::String { .. } => {}
            Type::Enum(info) if info.is_unit_only() => {
                if info.variant(k).is_none() {
                    self.fail(format!("'{k}' is not a {}", info.name));
                }
            }
            other => self.fail(format!("map keys of {other:?} are not supported")),
        }
    }

    /// The fields of a struct (or struct variant) in `object`; `tag` is the internal tag
    /// field, which is not one of them.
    fn fields(
        &mut self,
        fields: &[Field],
        closed: bool,
        object: &Map<String, Value>,
        tag: Option<&str>,
    ) {
        for field in fields {
            match object.get(field.name) {
                Some(v) => self.child(field.name, |c| c.value(field.ty(), v, &field.hints)),
                None if field.required() => self.fail(format!("missing '{}'", field.name)),
                None => {}
            }
        }
        if closed || self.strict {
            for k in object.keys() {
                if Some(k.as_str()) != tag && !fields.iter().any(|f| f.name == k) {
                    self.fail(format!("unknown field '{k}'"));
                }
            }
        }
    }

    fn content(&mut self, info: &EnumInfo, kind_: &VariantKind, v: &Value) {
        match kind_ {
            VariantKind::Unit => {
                if !v.is_null() {
                    self.fail(format!("expected no content, found {}", kind(v)));
                }
            }
            VariantKind::Newtype(inner) => self.value(inner(), v, &Hints::NONE),
            VariantKind::Struct(fields) => match v.as_object() {
                Some(object) => self.fields(fields, info.closed, object, None),
                None => self.fail(format!("expected an object, found {}", kind(v))),
            },
        }
    }

    fn variant(&mut self, info: &EnumInfo, v: &Value) {
        let names = || {
            info.variants
                .iter()
                .map(|v| v.name)
                .collect::<Vec<_>>()
                .join(", ")
        };
        match info.tagging {
            Tagging::External => match v {
                Value::String(s) => match info.variant(s) {
                    Some(variant) if matches!(variant.kind, VariantKind::Unit) => {}
                    Some(_) => self.fail(format!("variant '{s}' has content")),
                    None => self.fail(format!("'{s}' is not one of {}", names())),
                },
                Value::Object(object) if object.len() == 1 => {
                    let (name, content) = object.iter().next().expect("one entry");
                    match info.variant(name) {
                        Some(variant) => {
                            self.child(name.clone(), |c| c.content(info, &variant.kind, content));
                        }
                        None => self.fail(format!("'{name}' is not one of {}", names())),
                    }
                }
                other => self.fail(format!(
                    "expected a {} variant, found {}",
                    info.name,
                    kind(other)
                )),
            },
            Tagging::Internal { tag } | Tagging::Adjacent { tag, .. } => {
                let Some(object) = v.as_object() else {
                    return self.fail(format!(
                        "expected an object ({}), found {}",
                        info.name,
                        kind(v)
                    ));
                };
                let Some(name) = object.get(tag).and_then(Value::as_str) else {
                    return self.fail(format!("missing the '{tag}' string"));
                };
                let Some(variant) = info.variant(name) else {
                    return self.fail(format!("'{name}' is not one of {}", names()));
                };
                if let Tagging::Adjacent { content, .. } = info.tagging {
                    let value = object.get(content).unwrap_or(&Value::Null);
                    self.child(content, |c| c.content(info, &variant.kind, value));
                    return;
                }
                match variant.kind {
                    VariantKind::Unit => self.fields(&[], info.closed, object, Some(tag)),
                    VariantKind::Struct(fields) => {
                        self.fields(fields, info.closed, object, Some(tag));
                    }
                    VariantKind::Newtype(inner) => match inner() {
                        Type::Struct(s) => self.fields(s.fields, s.closed, object, Some(tag)),
                        other => self.fail(format!(
                            "an internally tagged newtype of {other:?} is not supported"
                        )),
                    },
                }
            }
            Tagging::Untagged => {
                let fits = info.variants.iter().any(|variant| {
                    let mut c = Checker {
                        strict: self.strict,
                        path: Vec::new(),
                        problems: Vec::new(),
                    };
                    c.content(info, &variant.kind, v);
                    c.problems.is_empty()
                });
                if !fits {
                    self.fail(format!("matches no variant of {}", info.name));
                }
            }
        }
    }
}

fn is_guid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.iter().map(|g| g.len()).eq([8, 4, 4, 4, 12])
        && groups
            .iter()
            .all(|g| g.bytes().all(|b| b.is_ascii_hexdigit()))
}

const SAMPLE_GUID: &str = "00000000-0000-4000-8000-000000000001";

/// A value of `ty` with only the fields JSON must have, the first variant of each enum and
/// numbers as close to 0 as their range allows.
pub fn minimal(ty: Type) -> Value {
    build(ty, false, &Hints::NONE, 0)
}

/// A value of `ty` with every field (each `Option` and collection holding one value), the
/// last variant of each enum and numbers as close to 1 as their range allows.
pub fn maximal(ty: Type) -> Value {
    build(ty, true, &Hints::NONE, 0)
}

fn number(base: f64, hints: &Hints, integer: bool) -> f64 {
    let mut n = base;
    if let Some(min) = hints.min {
        n = n.max(if integer { min.ceil() } else { min });
    }
    if let Some(max) = hints.max {
        n = n.min(if integer { max.floor() } else { max });
    }
    n
}

fn build(ty: Type, full: bool, hints: &Hints, depth: u32) -> Value {
    // Recursive types: past some depth only what is required (empty collections, no
    // options), and give up on types that require themselves.
    if depth > 64 {
        return Value::Null;
    }
    let full = full && depth <= 12;
    let base = if full { 1.0 } else { 0.0 };
    let next = |ty: Type, hints: &Hints| build(ty, full, hints, depth + 1);
    match ty {
        Type::Bool => Value::Bool(full),
        Type::Int { signed, .. } => {
            let n = number(base, hints, true);
            if signed {
                Value::from(n as i64)
            } else {
                Value::from(n as u64)
            }
        }
        Type::Float { .. } => serde_json::Number::from_f64(number(base, hints, false))
            .map_or(Value::Null, Value::Number),
        Type::String { format } => Value::from(match format {
            Some("guid") => SAMPLE_GUID.to_owned(),
            Some("blake3") => "0".repeat(64),
            _ if full => "x".to_owned(),
            _ => String::new(),
        }),
        Type::AssetRef { .. } => Value::from(SAMPLE_GUID),
        Type::Json => Value::Null,
        Type::Option(inner) if full => next(inner(), hints),
        Type::Option(_) => Value::Null,
        Type::List(inner) if full => Value::Array(vec![next(inner(), hints)]),
        Type::List(_) => Value::Array(Vec::new()),
        Type::Array(inner, len) => Value::Array((0..len).map(|_| next(inner(), hints)).collect()),
        Type::Map { key, value } => {
            let mut object = Map::new();
            if full {
                let k = match key() {
                    Type::Enum(info) => info.variants.first().map_or("key", |v| v.name),
                    _ => "key",
                };
                object.insert(k.to_owned(), next(value(), hints));
            }
            Value::Object(object)
        }
        Type::Struct(info) => Value::Object(build_fields(info.fields, full, depth)),
        Type::Enum(info) => {
            let variant = if full {
                info.variants.last()
            } else {
                info.variants.first()
            };
            let Some(variant) = variant else {
                return Value::Null;
            };
            let content = match variant.kind {
                VariantKind::Unit => None,
                VariantKind::Newtype(inner) => Some(next(inner(), &Hints::NONE)),
                VariantKind::Struct(fields) => {
                    Some(Value::Object(build_fields(fields, full, depth)))
                }
            };
            let name = Value::from(variant.name);
            match (info.tagging, content) {
                (Tagging::External, None) => name,
                (Tagging::External, Some(c)) => {
                    Value::Object(Map::from_iter([(variant.name.to_owned(), c)]))
                }
                (Tagging::Internal { tag }, c) => {
                    let mut object = match c {
                        Some(Value::Object(o)) => o,
                        _ => Map::new(),
                    };
                    object.insert(tag.to_owned(), name);
                    Value::Object(object)
                }
                (Tagging::Adjacent { tag, content }, c) => {
                    let mut object = Map::from_iter([(tag.to_owned(), name)]);
                    if let Some(c) = c {
                        object.insert(content.to_owned(), c);
                    }
                    Value::Object(object)
                }
                (Tagging::Untagged, c) => c.unwrap_or(Value::Null),
            }
        }
    }
}

fn build_fields(fields: &[Field], full: bool, depth: u32) -> Map<String, Value> {
    fields
        .iter()
        .filter(|f| full || f.required())
        .map(|f| (f.name.to_owned(), build(f.ty(), full, &f.hints, depth + 1)))
        .collect()
}
