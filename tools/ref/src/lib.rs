//! `fe_ref`: the CPU reference path tracer (reference-validation.md, level 2).
//!
//! A small, deterministic, double-precision unidirectional path tracer. It renders tiny
//! scenes (analytic setups, the Cornell box, material spheres, up to ~100k triangles) on any
//! machine without a GPU, and is the independent check the GPU reference path tracer must
//! agree with. Its own correctness rests on the analytic suite (level 1): scenes with a
//! closed-form answer, which the tests render and compare.
//!
//! - **Light transport:** next-event estimation and BSDF sampling combined with MIS (power
//!   heuristic), Russian roulette, a maximum depth; light-only and BSDF-only strategies for
//!   cross-checks; contribution masks (emitted, direct, indirect).
//! - **Materials:** Lambert and the engine's standard metallic-roughness model (GGX, VNDF
//!   sampling).
//! - **Lights:** emissive spheres and triangles, point and directional lights, uniform sky.
//! - **Output:** linear HDR EXR of the mean and of the variance of the mean per pixel.
//!
//! - **GPU:** [`gpu`] renders the same scenes with the GPU reference path tracer
//!   (`fe_render::reference`) for the CPU↔GPU agreement test and `fe-ref render --gpu`.
//!
//! This is a tool crate: it is never linked into packaged builds.

pub mod bsdf;
pub mod camera;
pub mod geometry;
#[cfg(windows)]
pub mod gpu;
pub mod render;
pub mod sampling;
pub mod scene;
pub mod scenes;

pub use bsdf::Material;
pub use camera::Camera;
pub use render::{Contributions, PixelFilter, Render, RenderSettings, Strategy, render};
pub use scene::{Emission, Scene, SceneBuilder};

/// A double-precision vector (scene coordinates).
pub fn glam_vec3(x: f64, y: f64, z: f64) -> fe_math::glam::DVec3 {
    fe_math::glam::DVec3::new(x, y, z)
}

#[cfg(test)]
mod tests;
