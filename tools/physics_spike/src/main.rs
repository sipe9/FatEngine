//! D-011 physics spike: the same scenes on Box3D and on Jolt.
//!
//! Each library sits behind one small C interface (csrc/spike.h) and is measured the same way:
//! a 1,015-cube pyramid (stacking, cost), a pile of 1,000 falling cubes (cost under contact),
//! repeatability across runs and worker counts, save/restore with a bit-exact re-run (networking
//! rule N9) also with 20,000 statics, the pyramid 10 and 100 km from the origin with
//! double-precision positions, and raycasts.
//! Box3D runs its tasks on `fe_core::jobs`; Jolt uses its own thread pool in the spike.
//!
//! The libraries' sources are not in the repository: `tools/physics_spike/fetch.cmd` puts the
//! pinned tags in `vendor/`. Run with `cargo run -p fe_physics_spike --release [-- --json FILE] [--only box3d|jolt]`.

#[cfg(fe_spike_vendor)]
mod ffi;
#[cfg(fe_spike_vendor)]
mod scenes;

// Without the sources the libraries' Rust side is compiled out.
#[cfg(not(fe_spike_vendor))]
use {fe_core as _, serde_json as _};

#[cfg(not(fe_spike_vendor))]
fn main() {
    eprintln!(
        "fe-physics-spike: built without the libraries' sources. Run tools/physics_spike/fetch.cmd \
         (Box3D {}, Jolt {}), then build again.",
        env!("FE_SPIKE_BOX3D_TAG"),
        env!("FE_SPIKE_JOLT_TAG")
    );
    std::process::exit(2);
}

#[cfg(fe_spike_vendor)]
fn main() {
    use ffi::{Box3d, Jolt};

    let args: Vec<String> = std::env::args().collect();
    let json_path = args
        .iter()
        .position(|a| a == "--json")
        .and_then(|i| args.get(i + 1));
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    if cfg!(debug_assertions) {
        println!("note: a debug build; run with --release for timings");
    }
    println!(
        "# D-011 physics spike: Box3D {} vs Jolt {}, {cores} hardware threads, 60 Hz steps",
        env!("FE_SPIKE_BOX3D_TAG"),
        env!("FE_SPIKE_JOLT_TAG")
    );
    println!(
        "Box3D: 4 sub-steps (its default). Jolt: 1 collision step, 10 velocity / 2 position iterations (its defaults)."
    );

    let only = args
        .iter()
        .position(|a| a == "--only")
        .and_then(|i| args.get(i + 1))
        .map(|s| s.to_lowercase());
    let wanted = |name: &str| only.as_deref().is_none_or(|o| o == name);
    let box3d = wanted("box3d")
        .then(|| scenes::measure(Box3d::LABEL, &|workers| Box3d::new(workers, 4), cores));
    let jolt = wanted("jolt")
        .then(|| scenes::measure(Jolt::LABEL, &|workers| Jolt::new(workers, 1), cores));

    if let Some(path) = json_path {
        let report = serde_json::json!({
            "box3d_tag": env!("FE_SPIKE_BOX3D_TAG"),
            "jolt_tag": env!("FE_SPIKE_JOLT_TAG"),
            "hardware_threads": cores,
            "release": !cfg!(debug_assertions),
            "box3d": box3d,
            "jolt": jolt,
        });
        std::fs::write(path, serde_json::to_string_pretty(&report).expect("json"))
            .expect("write the report");
        println!("\nreport written to {path}");
    }
}
