//! Descriptions of the standard types, as serde_json writes them.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use crate::{Reflect, Type};

macro_rules! ints {
    ($($t:ty => $signed:expr, $bits:expr;)*) => {$(
        impl Reflect for $t {
            fn reflect() -> Type {
                Type::Int { signed: $signed, bits: $bits }
            }
        }
    )*};
}

ints! {
    u8 => false, 8;
    u16 => false, 16;
    u32 => false, 32;
    u64 => false, 64;
    usize => false, 64;
    i8 => true, 8;
    i16 => true, 16;
    i32 => true, 32;
    i64 => true, 64;
    isize => true, 64;
}

impl Reflect for bool {
    fn reflect() -> Type {
        Type::Bool
    }
}

impl Reflect for f32 {
    fn reflect() -> Type {
        Type::Float { bits: 32 }
    }
}

impl Reflect for f64 {
    fn reflect() -> Type {
        Type::Float { bits: 64 }
    }
}

impl Reflect for String {
    fn reflect() -> Type {
        Type::String { format: None }
    }
}

impl Reflect for PathBuf {
    fn reflect() -> Type {
        Type::String {
            format: Some("path"),
        }
    }
}

impl Reflect for serde_json::Value {
    fn reflect() -> Type {
        Type::Json
    }
}

impl<T: Reflect> Reflect for Option<T> {
    fn reflect() -> Type {
        Type::Option(T::reflect)
    }
}

impl<T: Reflect> Reflect for Box<T> {
    fn reflect() -> Type {
        T::reflect()
    }
}

impl<T: Reflect> Reflect for Vec<T> {
    fn reflect() -> Type {
        Type::List(T::reflect)
    }
}

impl<T: Reflect> Reflect for BTreeSet<T> {
    fn reflect() -> Type {
        Type::List(T::reflect)
    }
}

impl<T: Reflect, const N: usize> Reflect for [T; N] {
    fn reflect() -> Type {
        Type::Array(T::reflect, N)
    }
}

impl<K: Reflect, V: Reflect> Reflect for BTreeMap<K, V> {
    fn reflect() -> Type {
        Type::Map {
            key: K::reflect,
            value: V::reflect,
        }
    }
}

impl<K: Reflect, V: Reflect, S> Reflect for HashMap<K, V, S> {
    fn reflect() -> Type {
        Type::Map {
            key: K::reflect,
            value: V::reflect,
        }
    }
}
