//! Builds Jolt Physics (third_party/jolt) and our C layer (csrc/) into one static library.
//!
//! Jolt and every translation unit that includes it must see the same defines, or the layouts
//! of its types disagree (third_party/jolt/README.md). Jolt is optimised in debug builds too,
//! where it keeps its asserts: unoptimised it is about 20 times slower.

use std::path::{Path, PathBuf};

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let jolt = root.join("../../third_party/jolt");
    let csrc = root.join("csrc");
    println!("cargo::rerun-if-changed=csrc");
    println!("cargo::rerun-if-changed=../../third_party/jolt");

    let debug = std::env::var("PROFILE").is_ok_and(|p| p == "debug");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc");
    let x86_64 = std::env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|a| a == "x86_64");

    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .warnings(false)
        .opt_level(2)
        .include(&jolt)
        .include(&csrc)
        .files(sources(
            &jolt.join("Jolt"),
            &["Compute/DX12", "Compute/VK", "Compute/MTL", "Compute/CPU"],
        ))
        .file(csrc.join("fe_jolt.cpp"));
    build.define("JPH_DOUBLE_PRECISION", None);
    build.define("JPH_CROSS_PLATFORM_DETERMINISTIC", None);
    if x86_64 {
        for define in [
            "JPH_USE_SSE4_1",
            "JPH_USE_SSE4_2",
            "JPH_USE_AVX",
            "JPH_USE_AVX2",
            "JPH_USE_LZCNT",
            "JPH_USE_TZCNT",
            "JPH_USE_F16C",
        ] {
            build.define(define, None);
        }
    }
    if debug {
        build.define("JPH_ENABLE_ASSERTS", None);
    } else {
        build.define("NDEBUG", None);
    }
    if msvc {
        build.flag("/fp:precise").flag("/GR-");
        if x86_64 {
            build.flag("/arch:AVX2");
        }
    } else {
        build.flag("-ffp-contract=off").flag("-fno-rtti");
        if x86_64 {
            for flag in ["-mavx2", "-mbmi", "-mpopcnt", "-mlzcnt", "-mf16c"] {
                build.flag(flag);
            }
        }
    }
    build.compile("fe_jolt");
}

/// Every `.cpp` under `dir`, sorted, skipping the subfolders in `skip`.
fn sources(dir: &Path, skip: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d)
            .expect("read third_party/jolt")
            .flatten()
        {
            let path = entry.path();
            let rel = path
                .strip_prefix(dir)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if skip.iter().any(|s| rel == *s) {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "cpp") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}
