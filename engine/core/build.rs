//! Bakes the build configuration name (set by `fe build`) into the binary.

fn main() {
    println!("cargo::rerun-if-env-changed=FE_BUILD_CONFIG");
    let config = std::env::var("FE_BUILD_CONFIG").unwrap_or_else(|_| "unspecified".to_owned());
    println!("cargo::rustc-env=FE_BUILD_CONFIG={config}");
}
