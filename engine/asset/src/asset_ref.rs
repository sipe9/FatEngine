//! Typed asset references (D-008): assets refer to each other by GUID, never by path, so
//! moving or renaming an asset never breaks a reference.

use std::fmt;
use std::marker::PhantomData;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Guid;

/// A reference to an asset of type `T` by its GUID. Serialized as the bare GUID string, so
/// intermediate files stay readable and the asset registry finds references generically.
pub struct AssetRef<T> {
    guid: Guid,
    _type: PhantomData<fn() -> T>,
}

impl<T> AssetRef<T> {
    pub const fn new(guid: Guid) -> AssetRef<T> {
        AssetRef {
            guid,
            _type: PhantomData,
        }
    }

    pub const fn guid(&self) -> Guid {
        self.guid
    }
}

/// Described as a reference to the asset kind its marker type names.
impl<T: fe_reflect::AssetKind> fe_reflect::Reflect for AssetRef<T> {
    fn reflect() -> fe_reflect::Type {
        fe_reflect::Type::AssetRef { kind: T::NAME }
    }
}

// Manual impls: `T` is only a marker and need not implement anything.
impl<T> Clone for AssetRef<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for AssetRef<T> {}
impl<T> PartialEq for AssetRef<T> {
    fn eq(&self, other: &Self) -> bool {
        self.guid == other.guid
    }
}
impl<T> Eq for AssetRef<T> {}
impl<T> PartialOrd for AssetRef<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl<T> Ord for AssetRef<T> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.guid.cmp(&other.guid)
    }
}
impl<T> std::hash::Hash for AssetRef<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.guid.hash(state);
    }
}

impl<T> fmt::Debug for AssetRef<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let type_name = std::any::type_name::<T>();
        let short = type_name.rsplit("::").next().unwrap_or(type_name);
        write!(f, "AssetRef<{short}>({})", self.guid)
    }
}

impl<T> Serialize for AssetRef<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.guid.serialize(serializer)
    }
}

impl<'de, T> Deserialize<'de> for AssetRef<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<AssetRef<T>, D::Error> {
        let guid = Guid::deserialize(deserializer)?;
        if guid.is_nil() {
            return Err(serde::de::Error::custom("asset reference to the nil GUID"));
        }
        Ok(AssetRef::new(guid))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mesh;

    #[test]
    fn serializes_as_the_bare_guid_and_rejects_nil() {
        let r: AssetRef<Mesh> = AssetRef::new(
            "9b1f7c52-0a4e-4d61-9a39-2f4b8a0c1d2e"
                .parse()
                .expect("guid"),
        );
        let json = serde_json::to_string(&r).expect("serialize");
        assert_eq!(json, "\"9b1f7c52-0a4e-4d61-9a39-2f4b8a0c1d2e\"");
        let back: AssetRef<Mesh> = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, r);
        assert!(format!("{r:?}").starts_with("AssetRef<Mesh>("));
        let nil = format!("\"{}\"", Guid::NIL);
        assert!(serde_json::from_str::<AssetRef<Mesh>>(&nil).is_err());
        // Postcard (cooked formats) carries the 16 GUID bytes.
        let bytes = postcard::to_stdvec(&r).expect("postcard");
        let back: AssetRef<Mesh> = postcard::from_bytes(&bytes).expect("postcard back");
        assert_eq!(back, r);
    }
}
