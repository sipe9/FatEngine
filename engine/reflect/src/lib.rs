//! FatEngine reflection (D-029): a static description of each reflected type's JSON form,
//! as serde reads and writes it.
//!
//! Values are not read or written through reflection: serde does that (intermediate assets
//! are canonical JSON, D-008, and the editor model edits them as JSON trees). A description
//! says what that JSON looks like (fields, enum variants, which fields may be left out) plus
//! what people and tools need to edit it: doc comments and editor hints. From it come the
//! inspector's property schemas ([`schema`]), the TypeScript types of the editor UI
//! ([`typescript`]) and checks of JSON against the type ([`check()`]).
//!
//! ```
//! use fe_reflect::{Reflect, Type};
//!
//! /// Exponential height fog.
//! #[derive(Reflect, serde::Serialize, serde::Deserialize)]
//! #[serde(deny_unknown_fields)]
//! struct Fog {
//!     /// Extinction per metre.
//!     #[reflect(min = 0.0, max = 1.0, unit = "1/m")]
//!     density: f32,
//!     #[serde(default, skip_serializing_if = "Option::is_none")]
//!     color: Option<[f32; 3]>,
//! }
//!
//! let Type::Struct(info) = Fog::reflect() else { unreachable!() };
//! assert_eq!(info.fields[0].name, "density");
//! assert_eq!(info.fields[0].hints.max, Some(1.0));
//! assert!(!info.fields[1].required());
//! assert!(fe_reflect::check(Fog::reflect(), &serde_json::json!({"density": 2.0})).is_err());
//! ```

// The derive names `::fe_reflect`, which this crate's own tests use too.
extern crate self as fe_reflect;

#[doc(hidden)]
pub use serde_json;

/// A field's default value as JSON (used by the derive). A value that does not serialize
/// counts as none.
#[doc(hidden)]
pub fn default_json<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

mod check;
mod impls;
mod registry;
pub mod schema;
pub mod typescript;

pub use check::{Problem, check, check_strict, maximal, minimal};
pub use fe_reflect_derive::Reflect;
pub use registry::{Named, Registry};

/// A reflected type: describes the JSON form of its values.
pub trait Reflect {
    fn reflect() -> Type;
}

/// The marker type of an asset reference (`AssetRef<Material>`): names the kind of asset it
/// points at, for the editor's asset pickers.
pub trait AssetKind {
    /// The asset kind (`material`, `mesh`, ...).
    const NAME: &'static str;
}

/// A type, described lazily (types may be recursive).
pub type TypeFn = fn() -> Type;

/// The JSON form of a type.
#[derive(Debug, Clone, Copy)]
pub enum Type {
    Bool,
    /// A JSON integer of the given width.
    Int {
        signed: bool,
        bits: u8,
    },
    Float {
        bits: u8,
    },
    /// A string, optionally of a known format (`guid`, `blake3`, `path`).
    String {
        format: Option<&'static str>,
    },
    /// A reference to an asset (its GUID as a string).
    AssetRef {
        kind: &'static str,
    },
    /// `null` or the value (a missing field reads as `null`).
    Option(TypeFn),
    /// A JSON array of any length.
    List(TypeFn),
    /// A JSON array of exactly this length.
    Array(TypeFn, usize),
    /// A JSON object whose keys are strings (`String`, or a unit-variant enum's names).
    Map {
        key: TypeFn,
        value: TypeFn,
    },
    Struct(&'static StructInfo),
    Enum(&'static EnumInfo),
    /// Any JSON value (a document tree, a command's arguments): no shape to describe.
    Json,
}

impl Type {
    /// The Rust name of a struct or enum.
    pub fn name(&self) -> Option<&'static str> {
        match self {
            Type::Struct(s) => Some(s.name),
            Type::Enum(e) => Some(e.name),
            _ => None,
        }
    }
}

/// A struct: a JSON object.
#[derive(Debug)]
pub struct StructInfo {
    /// The Rust type's name.
    pub name: &'static str,
    /// The Rust module it is defined in.
    pub module: &'static str,
    pub doc: &'static str,
    /// In serialization order.
    pub fields: &'static [Field],
    /// Unknown fields are rejected (`deny_unknown_fields`).
    pub closed: bool,
}

/// A field of a struct or struct variant.
#[derive(Debug)]
pub struct Field {
    /// The name in JSON (after serde's renames).
    pub name: &'static str,
    pub ty: TypeFn,
    pub doc: &'static str,
    /// serde fills in a default when it is missing.
    pub default: bool,
    /// That default as JSON (from `Default` or serde's `default = "path"`).
    pub default_value: Option<fn() -> serde_json::Value>,
    /// serde leaves it out when it has its default value (`skip_serializing_if`).
    pub skip_if_default: bool,
    pub hints: Hints,
}

impl Field {
    pub fn ty(&self) -> Type {
        (self.ty)()
    }

    /// JSON must have it: it has no default and is not an `Option` (serde reads a missing
    /// `Option` as `None`).
    pub fn required(&self) -> bool {
        !self.default && !matches!(self.ty(), Type::Option(_))
    }

    /// It may be absent from JSON, read or written.
    pub fn optional(&self) -> bool {
        !self.required() || self.skip_if_default
    }
}

/// Editor hints for a field. Numeric hints apply to the numbers in it (each element of an
/// array, the value inside an `Option`). `min` and `max` are the valid range, inclusive (the
/// checks reject values outside it); `step` is a UI granularity.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Hints {
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
    /// Display unit (`lux`, `m`, `degrees`).
    pub unit: Option<&'static str>,
    /// The widget to edit it with (`color`, `direction`, `angle`).
    pub widget: Option<&'static str>,
    /// Inspector grouping.
    pub category: Option<&'static str>,
}

impl Hints {
    pub const NONE: Hints = Hints {
        min: None,
        max: None,
        step: None,
        unit: None,
        widget: None,
        category: None,
    };

    pub fn is_empty(&self) -> bool {
        *self == Hints::NONE
    }
}

/// An enum.
#[derive(Debug)]
pub struct EnumInfo {
    pub name: &'static str,
    pub module: &'static str,
    pub doc: &'static str,
    pub tagging: Tagging,
    pub variants: &'static [Variant],
    /// Unknown fields in struct variants are rejected (`deny_unknown_fields`).
    pub closed: bool,
}

impl EnumInfo {
    /// Every variant is a unit variant, written as its name (a string enum).
    pub fn is_unit_only(&self) -> bool {
        matches!(self.tagging, Tagging::External)
            && self
                .variants
                .iter()
                .all(|v| matches!(v.kind, VariantKind::Unit))
    }

    pub fn variant(&self, name: &str) -> Option<&'static Variant> {
        self.variants.iter().find(|v| v.name == name)
    }
}

/// How an enum's variant is written (serde's enum representations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tagging {
    /// `"unit"` or `{"variant": content}` (serde's default).
    External,
    /// `{"<tag>": "variant", ...fields}`.
    Internal { tag: &'static str },
    /// `{"<tag>": "variant", "<content>": content}`.
    Adjacent {
        tag: &'static str,
        content: &'static str,
    },
    /// The content alone.
    Untagged,
}

#[derive(Debug)]
pub struct Variant {
    /// The name in JSON (after serde's renames).
    pub name: &'static str,
    pub doc: &'static str,
    pub kind: VariantKind,
}

#[derive(Debug)]
pub enum VariantKind {
    Unit,
    Newtype(TypeFn),
    Struct(&'static [Field]),
}
