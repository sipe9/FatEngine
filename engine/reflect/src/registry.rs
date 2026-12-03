//! A set of reflected types: everything reachable from some root types (asset formats),
//! each named struct and enum once, by name. Schemas and generated TypeScript come from a
//! registry.

use std::collections::BTreeMap;

use crate::{EnumInfo, StructInfo, Type, VariantKind};

/// A named type in a registry.
#[derive(Debug, Clone, Copy)]
pub enum Named {
    Struct(&'static StructInfo),
    Enum(&'static EnumInfo),
}

impl Named {
    pub fn name(&self) -> &'static str {
        match self {
            Named::Struct(s) => s.name,
            Named::Enum(e) => e.name,
        }
    }

    fn module(&self) -> &'static str {
        match self {
            Named::Struct(s) => s.module,
            Named::Enum(e) => e.module,
        }
    }

    fn same(&self, other: &Named) -> bool {
        self.name() == other.name() && self.module() == other.module()
    }
}

/// Named types by name, and root types by key.
#[derive(Debug, Default)]
pub struct Registry {
    types: BTreeMap<&'static str, Named>,
    roots: BTreeMap<String, Type>,
}

impl Registry {
    pub fn new() -> Registry {
        Registry::default()
    }

    /// Adds `ty` as the root type for `key` (an asset format, such as `fe.map`), with every
    /// type it reaches. Two different types with one name are an error: generated code
    /// names types by their Rust name alone.
    pub fn add_root(&mut self, key: &str, ty: Type) -> Result<(), String> {
        self.add(ty)?;
        self.roots.insert(key.to_owned(), ty);
        Ok(())
    }

    /// Adds `ty` and every type it reaches.
    pub fn add(&mut self, ty: Type) -> Result<(), String> {
        let named = match ty {
            Type::Struct(s) => Named::Struct(s),
            Type::Enum(e) => Named::Enum(e),
            Type::Option(inner) | Type::List(inner) | Type::Array(inner, _) => {
                return self.add(inner());
            }
            Type::Map { key, value } => {
                self.add(key())?;
                return self.add(value());
            }
            _ => return Ok(()),
        };
        if let Some(existing) = self.types.get(named.name()) {
            if existing.same(&named) {
                return Ok(());
            }
            return Err(format!(
                "two types are named {}: in {} and {}",
                named.name(),
                existing.module(),
                named.module()
            ));
        }
        self.types.insert(named.name(), named);
        match named {
            Named::Struct(s) => {
                for field in s.fields {
                    self.add(field.ty())?;
                }
            }
            Named::Enum(e) => {
                for variant in e.variants {
                    match variant.kind {
                        VariantKind::Unit => {}
                        VariantKind::Newtype(inner) => self.add(inner())?,
                        VariantKind::Struct(fields) => {
                            for field in fields {
                                self.add(field.ty())?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The named types, by name.
    pub fn types(&self) -> impl Iterator<Item = Named> + '_ {
        self.types.values().copied()
    }

    pub fn get(&self, name: &str) -> Option<Named> {
        self.types.get(name).copied()
    }

    /// The root types, by key.
    pub fn roots(&self) -> impl Iterator<Item = (&str, Type)> + '_ {
        self.roots.iter().map(|(k, t)| (k.as_str(), *t))
    }
}
