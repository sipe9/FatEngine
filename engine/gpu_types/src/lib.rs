//! GPU-shared struct definitions ([shader-pipeline.md](../../../docs/features/shader-pipeline.md)).
//!
//! `#[derive(GpuStruct)]` on a `#[repr(C)]` struct:
//! - checks **at compile time** that every field sits where HLSL puts it in a structured /
//!   byte-address buffer (32-bit scalars, vectors and matrices, 4-byte aligned, no padding),
//!   so Rust and shader layouts cannot drift apart;
//! - makes the struct plain-old-data ([`bytes_of`], [`from_bytes`]);
//! - provides its HLSL declaration; `fe-shader gen-types` writes all registered structs into
//!   `engine/content/Shaders/Generated/GpuTypes.hlsl`, and CI fails if that file is stale.
//!
//! Supported field types: `f32`, `u32`, `i32`, 2–4 component arrays of those (`float2` …
//! `int4`), `[[f32; 4]; 3]` (`float3x4`), `[[f32; 4]; 4]` (`float4x4`, row-major, compiled with
//! `-Zpr`), and other `GpuStruct`s. Layout rule: the structured-buffer layout. Constant buffers
//! and root constants use stricter 16-byte packing; structs used there must keep vectors from
//! straddling 16-byte boundaries (checked when the universal root signature lands, M2.4).

pub use fe_gpu_types_derive::GpuStruct;

// The derive names `::fe_gpu_types`; this lets it work inside this crate too (tests).
extern crate self as fe_gpu_types;

/// A type with a fixed HLSL equivalent that is plain data.
///
/// # Safety
/// Implementors guarantee that the type
/// - is exactly `SIZE` bytes with no padding (every byte is initialized),
/// - is valid for **every** bit pattern (GPU readbacks construct it from arbitrary bytes via
///   [`from_bytes`]),
/// - has 4-byte alignment and the HLSL structured-buffer layout `hlsl_decl` describes.
///
/// Only this crate (32-bit scalars, vectors, matrices) and `#[derive(GpuStruct)]` implement it.
/// Code outside cannot opt a restricted-value type in without writing `unsafe`:
///
/// ```compile_fail,E0200
/// #[derive(Clone, Copy)]
/// #[repr(transparent)]
/// struct Flag(bool); // 1 byte, only 0 and 1 are valid: must never come from GPU bytes
///
/// impl fe_gpu_types::GpuType for Flag {
///     const SIZE: usize = 4;
///     fn hlsl_decl(name: &str) -> String {
///         format!("uint {name}")
///     }
/// }
/// ```
pub unsafe trait GpuType: Copy + 'static {
    /// Size in bytes in HLSL structured-buffer layout (equal to the Rust size).
    const SIZE: usize;
    /// HLSL declaration of a field of this type, e.g. `float3 position`.
    fn hlsl_decl(name: &str) -> String;
}

// SAFETY (all impls below): 32-bit integers and floats and arrays of them have no padding,
// accept every bit pattern and are 4-byte aligned; sizes match HLSL.
macro_rules! scalar {
    ($rust:ty, $hlsl:literal) => {
        // SAFETY: see the comment above the macro.
        unsafe impl GpuType for $rust {
            const SIZE: usize = 4;
            fn hlsl_decl(name: &str) -> String {
                format!(concat!($hlsl, " {}"), name)
            }
        }
        // SAFETY: see the comment above the macro.
        unsafe impl GpuType for [$rust; 2] {
            const SIZE: usize = 8;
            fn hlsl_decl(name: &str) -> String {
                format!(concat!($hlsl, "2 {}"), name)
            }
        }
        // SAFETY: see the comment above the macro.
        unsafe impl GpuType for [$rust; 3] {
            const SIZE: usize = 12;
            fn hlsl_decl(name: &str) -> String {
                format!(concat!($hlsl, "3 {}"), name)
            }
        }
        // SAFETY: see the comment above the macro.
        unsafe impl GpuType for [$rust; 4] {
            const SIZE: usize = 16;
            fn hlsl_decl(name: &str) -> String {
                format!(concat!($hlsl, "4 {}"), name)
            }
        }
    };
}

scalar!(f32, "float");
scalar!(u32, "uint");
scalar!(i32, "int");

// SAFETY: 12 f32s: no padding, every bit pattern valid, 4-byte aligned.
unsafe impl GpuType for [[f32; 4]; 3] {
    const SIZE: usize = 48;
    fn hlsl_decl(name: &str) -> String {
        format!("float3x4 {name}")
    }
}

// SAFETY: 16 f32s: no padding, every bit pattern valid, 4-byte aligned.
unsafe impl GpuType for [[f32; 4]; 4] {
    const SIZE: usize = 64;
    fn hlsl_decl(name: &str) -> String {
        format!("float4x4 {name}")
    }
}

/// One field of a [`GpuStruct`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuField {
    pub name: &'static str,
    /// HLSL declaration (`float3 position`).
    pub decl: String,
    pub offset: usize,
    pub size: usize,
}

/// A struct shared with shaders. Implemented by `#[derive(GpuStruct)]` only.
///
/// # Safety
/// Implementors are `#[repr(C)]`, contain only [`GpuType`] fields (whose `unsafe` contract
/// makes them plain data valid for every bit pattern) and have no padding; the derive verifies
/// the layout at compile time and relies on the field contracts for validity.
pub unsafe trait GpuStruct: GpuType {
    const NAME: &'static str;
    fn fields() -> Vec<GpuField>;

    /// The HLSL `struct` declaration.
    fn hlsl_definition() -> String {
        let mut out = format!("// {} bytes\nstruct {}\n{{\n", Self::SIZE, Self::NAME);
        for field in Self::fields() {
            out.push_str(&format!("    {}; // offset {}\n", field.decl, field.offset));
        }
        out.push_str("};\n");
        out
    }
}

/// A registered struct for header generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuStructInfo {
    pub name: &'static str,
    pub size: usize,
    pub definition: String,
}

pub fn info<T: GpuStruct>() -> GpuStructInfo {
    GpuStructInfo {
        name: T::NAME,
        size: T::SIZE,
        definition: T::hlsl_definition(),
    }
}

/// The generated HLSL header for `structs` (in the given order; dependencies first).
pub fn hlsl_header(structs: &[GpuStructInfo]) -> String {
    let mut out = String::from(
        "// Generated by `fe-shader gen-types` from Rust #[derive(GpuStruct)] types.\n\
         // Do not edit: change the Rust struct and regenerate (`fe shader gen-types`).\n\
         #pragma once\n",
    );
    for s in structs {
        out.push('\n');
        out.push_str(&s.definition);
    }
    out
}

fn is_builtin(decl: &str) -> bool {
    let ty = decl.split_whitespace().next().unwrap_or("");
    ["float", "uint", "int"].iter().any(|base| {
        ty.strip_prefix(base)
            .is_some_and(|rest| matches!(rest, "" | "2" | "3" | "4" | "3x4" | "4x4"))
    })
}

/// Checks that `T`'s structured-buffer layout is also valid HLSL constant-buffer layout of at
/// most `max_size` bytes (root constants, `ConstantBuffer<T>`): no field larger than a 16-byte
/// register or crossing a register boundary, and nested structs starting on a register.
pub fn check_constant_buffer_layout<T: GpuStruct>(max_size: usize) -> Result<(), String> {
    if T::SIZE > max_size {
        return Err(format!(
            "{} is {} bytes; constant data here is limited to {max_size}",
            T::NAME,
            T::SIZE
        ));
    }
    for f in T::fields() {
        if f.size > 16 {
            return Err(format!(
                "{}.{} ({} bytes) is larger than a 16-byte constant register",
                T::NAME,
                f.name,
                f.size
            ));
        }
        if f.offset / 16 != (f.offset + f.size - 1) / 16 {
            return Err(format!(
                "{}.{} (offset {}) crosses a 16-byte constant register boundary; reorder or pad",
                T::NAME,
                f.name,
                f.offset
            ));
        }
        if !is_builtin(&f.decl) && f.offset % 16 != 0 {
            return Err(format!(
                "{}.{}: nested structs must start on a 16-byte register in constant data",
                T::NAME,
                f.name
            ));
        }
    }
    Ok(())
}

/// The bytes of a slice of GPU structs (for uploads).
pub fn bytes_of<T: GpuStruct>(values: &[T]) -> &[u8] {
    // SAFETY: `GpuStruct` types are padding-free plain 32-bit data (trait contract).
    unsafe { std::slice::from_raw_parts(values.as_ptr().cast(), std::mem::size_of_val(values)) }
}

/// GPU structs read from bytes (for readbacks). `None` if the length is not a multiple of the
/// struct size.
pub fn from_bytes<T: GpuStruct>(bytes: &[u8]) -> Option<Vec<T>> {
    if T::SIZE == 0 || !bytes.len().is_multiple_of(T::SIZE) {
        return None;
    }
    let count = bytes.len() / T::SIZE;
    let mut out = Vec::<T>::with_capacity(count);
    // SAFETY: every bit pattern is a valid `T` (trait contract); the destination has room for
    // `count` values and does not overlap `bytes`.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.as_mut_ptr().cast::<u8>(), bytes.len());
        out.set_len(count);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
    #[repr(C)]
    struct Inner {
        a: [f32; 3],
        b: u32,
    }

    #[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
    #[repr(C)]
    struct Outer {
        inner: Inner,
        m: [[f32; 4]; 3],
        k: [i32; 2],
    }

    #[test]
    fn fields_and_offsets_follow_structured_buffer_layout() {
        let fields = Outer::fields();
        let summary: Vec<(&str, &str, usize)> = fields
            .iter()
            .map(|f| (f.name, f.decl.as_str(), f.offset))
            .collect();
        assert_eq!(
            summary,
            [
                ("inner", "Inner inner", 0),
                ("m", "float3x4 m", 16),
                ("k", "int2 k", 64)
            ]
        );
        assert_eq!(Outer::SIZE, 72);
        assert_eq!(Inner::SIZE, 16);
    }

    #[test]
    fn hlsl_header_lists_structs_in_order() {
        let header = hlsl_header(&[info::<Inner>(), info::<Outer>()]);
        assert!(header.starts_with("// Generated by `fe-shader gen-types`"));
        let inner = header.find("struct Inner").unwrap();
        let outer = header.find("struct Outer").unwrap();
        assert!(inner < outer);
        assert!(header.contains("    float3 a; // offset 0\n    uint b; // offset 12\n"));
    }

    #[derive(Debug, Clone, Copy, PartialEq, GpuStruct)]
    #[repr(C)]
    struct Straddles {
        a: u32,
        v: [f32; 4], // offset 4: crosses into the next register
    }

    #[test]
    fn constant_buffer_layout_rules() {
        assert_eq!(check_constant_buffer_layout::<Inner>(64), Ok(()));
        assert!(
            check_constant_buffer_layout::<Inner>(8)
                .unwrap_err()
                .contains("limited to 8")
        );
        assert!(
            check_constant_buffer_layout::<Straddles>(64)
                .unwrap_err()
                .contains("crosses")
        );
        assert!(
            check_constant_buffer_layout::<Outer>(128)
                .unwrap_err()
                .contains("larger")
        );
    }

    #[test]
    fn bytes_round_trip() {
        let values = [
            Inner {
                a: [1.0, 2.0, 3.0],
                b: 7,
            },
            Inner {
                a: [4.0, 5.0, 6.0],
                b: 9,
            },
        ];
        let bytes = bytes_of(&values);
        assert_eq!(bytes.len(), 32);
        assert_eq!(from_bytes::<Inner>(bytes).unwrap(), values);
        assert!(from_bytes::<Inner>(&bytes[..31]).is_none());
    }
}
