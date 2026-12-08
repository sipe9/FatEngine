//! Compiles Box3D and Jolt with the spike's C layers. Jolt is vendored in `third_party/jolt`;
//! Box3D is not, and `fetch.cmd` puts it in `vendor/`. Without it nothing native is built and the
//! binary says how to fetch it, so the workspace still builds and lints everywhere.

use std::path::{Path, PathBuf};

const BOX3D_TAG: &str = "v0.1.0";
const JOLT_TAG: &str = "v5.7.0 (third_party/jolt)";

fn main() {
    println!("cargo::rustc-check-cfg=cfg(fe_spike_vendor)");
    println!("cargo::rerun-if-changed=csrc");
    println!("cargo::rerun-if-changed=vendor");
    println!("cargo::rustc-env=FE_SPIKE_BOX3D_TAG={BOX3D_TAG}");
    println!("cargo::rustc-env=FE_SPIKE_JOLT_TAG={JOLT_TAG}");

    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let vendor = root.join("vendor");
    let box3d = vendor.join("box3d");
    let jolt = root.join("../../third_party/jolt");
    println!("cargo::rerun-if-changed=../../third_party/jolt");
    if !box3d.join("src/body.c").exists() || !jolt.join("Jolt/Jolt.h").exists() {
        return;
    }
    let release = std::env::var("PROFILE").is_ok_and(|p| p != "debug");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc");
    let csrc = root.join("csrc");

    // Box3D: C17, double-precision positions, its own defaults otherwise (SSE2 on x64).
    let mut b3 = cc::Build::new();
    b3.std("c17")
        .warnings(false)
        .include(box3d.join("include"))
        .include(box3d.join("src"))
        .include(&csrc)
        .define("BOX3D_DOUBLE_PRECISION", None)
        .files(sources(&box3d.join("src"), "c", &[]))
        .file(csrc.join("box3d_spike.c"));
    if release {
        b3.define("NDEBUG", None);
    }
    if msvc {
        b3.flag("/fp:precise");
    } else {
        b3.flag("-ffp-contract=off");
    }
    b3.compile("fe_spike_box3d");

    // Jolt: C++17, double precision, cross-platform deterministic, its default x64 SIMD (AVX2).
    let mut jph = cc::Build::new();
    jph.cpp(true)
        .std("c++17")
        .warnings(false)
        .include(&jolt)
        .include(&csrc)
        .files(sources(
            &jolt.join("Jolt"),
            "cpp",
            &["Compute/DX12", "Compute/VK", "Compute/MTL", "Compute/CPU"],
        ))
        .file(csrc.join("jolt_spike.cpp"));
    for define in [
        "JPH_DOUBLE_PRECISION",
        "JPH_CROSS_PLATFORM_DETERMINISTIC",
        "JPH_USE_SSE4_1",
        "JPH_USE_SSE4_2",
        "JPH_USE_AVX",
        "JPH_USE_AVX2",
        "JPH_USE_LZCNT",
        "JPH_USE_TZCNT",
        "JPH_USE_F16C",
    ] {
        jph.define(define, None);
    }
    if release {
        jph.define("NDEBUG", None);
    } else {
        jph.define("JPH_ENABLE_ASSERTS", None);
    }
    if msvc {
        jph.flag("/fp:precise").flag("/arch:AVX2").flag("/GR-");
    } else {
        jph.flag("-ffp-contract=off")
            .flag("-mavx2")
            .flag("-mbmi")
            .flag("-mpopcnt")
            .flag("-mlzcnt")
            .flag("-mf16c")
            .flag("-fno-rtti");
    }
    jph.compile("fe_spike_jolt");

    println!("cargo::rustc-cfg=fe_spike_vendor");
}

/// Every `.ext` file under `dir`, sorted, skipping the subfolders in `skip`.
fn sources(dir: &Path, ext: &str, skip: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).expect("read vendor dir").flatten() {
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
            } else if path.extension().is_some_and(|e| e == ext) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}
