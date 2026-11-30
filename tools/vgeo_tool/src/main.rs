//! `fe-vgeo`: builds the virtual geometry cluster DAG of an imported mesh and reports it.

use std::path::PathBuf;
use std::process::ExitCode;

use fe_vgeo_build::{BuildSettings, build, validate};

use crate::fmesh::load_fmesh;
use crate::view::{Coloring, cut, distant_view, frame, render_cut};

mod fmesh;
mod view;

const USAGE: &str = "\
Usage:
  fe-vgeo build <MESH.fmesh> [--max-triangles <N>] [--max-vertices <N>] [--group-size <N>]
  fe-vgeo view <MESH.fmesh> --out <DIR> [--cpu]

build  Clusterize, group and simplify the mesh into the cluster DAG (virtual-geometry.md),
       check its invariants and print the levels. Defaults: 128 triangles and 128 vertices
       per cluster, groups of 8 clusters.
view   Render LOD cuts at a 1-pixel error threshold with the reference path tracer (GPU unless
       --cpu): cut-x1/x4/x16/x64.png as if seen from 1, 4, 16 and 64 times the distance
       (same framing, one colour per cluster), and mixed.png, a close view coloured by level
       (blue: full detail ... red: coarsest).";

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("fe-vgeo: {message}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn number(name: &str, text: &str) -> Result<usize, String> {
    text.parse().map_err(|_| format!("invalid {name} '{text}'"))
}

fn run(args: Vec<String>) -> Result<ExitCode, String> {
    let mut args = args.into_iter();
    match args.next().as_deref() {
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        Some("build") => {
            let path = PathBuf::from(args.next().ok_or("missing mesh file")?);
            let mut settings = BuildSettings::default();
            while let Some(arg) = args.next() {
                let mut value = || args.next().ok_or(format!("missing value for {arg}"));
                match arg.as_str() {
                    "--max-triangles" => settings.max_triangles = number(&arg, &value()?)?,
                    "--max-vertices" => settings.max_vertices = number(&arg, &value()?)?,
                    "--group-size" => settings.group_size = number(&arg, &value()?)?,
                    _ => return Err(format!("unknown argument '{arg}'")),
                }
            }
            let (positions, indices) = load_fmesh(&path)?;
            let dag = build(&positions, &indices, &settings).map_err(|e| e.to_string())?;
            println!(
                "{}: {} triangles -> {} clusters in {} groups, {} levels, root {} triangles ({:.2} s)",
                path.display(),
                indices.len() / 3,
                dag.clusters.len(),
                dag.groups.len(),
                dag.levels.len(),
                dag.root_triangles(),
                dag.seconds
            );
            println!("level  clusters  triangles  groups  stuck  max error");
            for l in &dag.levels {
                println!(
                    "{:>5}  {:>8}  {:>9}  {:>6}  {:>5}  {:.6}",
                    l.level, l.clusters, l.triangles, l.groups, l.stuck_groups, l.max_error
                );
            }
            let mut problems = validate::check(&dag, &indices, &settings);
            // The cooked form: pages, BVH and proxy, as the mesh processor writes them.
            let (data, materials) = crate::fmesh::load_full(&path)?;
            let mesh = fe_vgeo_build::cook::SourceMesh {
                positions: &data.positions,
                normals: &data.normals,
                tangents: data.tangents.as_deref(),
                uv0: data.uv0.as_deref(),
                indices: &data.indices,
                materials: &materials,
            };
            let cook_settings = fe_vgeo_build::cook::CookSettings {
                build: settings,
                ..fe_vgeo_build::cook::CookSettings::default()
            };
            let started = std::time::Instant::now();
            let cooked =
                fe_vgeo_build::cook::cook(&mesh, &cook_settings).map_err(|e| e.to_string())?;
            let vg = &cooked.vgeo;
            let bytes: usize = vg.pages.iter().map(|p| p.bytes.len()).sum();
            let proxy: usize = cooked.proxy.iter().map(|(_, l)| l.len() / 3).sum();
            println!(
                "cooked: {} pages ({} root), {:.1} KiB ({:.1} bytes per source triangle), BVH {} nodes, proxy {proxy} triangles (error {:.6}), {:.2} s",
                vg.pages.len(),
                vg.root_pages,
                bytes as f64 / 1024.0,
                bytes as f64 / (indices.len() / 3) as f64,
                vg.bvh.len(),
                cooked.proxy_error,
                started.elapsed().as_secs_f64()
            );
            if let Err(e) = vg.validate(materials.iter().max().map_or(1, |m| *m as usize + 1)) {
                problems.push(format!("cooked: {e}"));
            }
            for p in &problems {
                println!("problem: {p}");
            }
            Ok(if problems.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Some("view") => {
            let path = PathBuf::from(args.next().ok_or("missing mesh file")?);
            let mut out: Option<PathBuf> = None;
            let mut gpu = true;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--out" => {
                        out = Some(PathBuf::from(args.next().ok_or("missing value for --out")?))
                    }
                    "--cpu" => gpu = false,
                    _ => return Err(format!("unknown argument '{arg}'")),
                }
            }
            let out = out.ok_or("--out is required")?;
            std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
            let (positions, indices) = load_fmesh(&path)?;
            let dag = build(&positions, &indices, &BuildSettings::default())
                .map_err(|e| e.to_string())?;
            let (camera, center, radius) = frame(&positions);
            let report = |name: &str, selection: &[u32]| {
                let tris: usize = selection
                    .iter()
                    .map(|c| dag.clusters[*c as usize].indices.len() / 3)
                    .sum();
                let mut levels: Vec<u32> = selection
                    .iter()
                    .map(|c| dag.clusters[*c as usize].level)
                    .collect();
                levels.sort_unstable();
                levels.dedup();
                println!(
                    "{name}: {} clusters, {tris} triangles, levels {levels:?}",
                    selection.len()
                );
            };
            for scale in [1.0, 4.0, 16.0, 64.0] {
                let view = distant_view(&camera, center, scale, 480.0);
                let selection = cut(&dag, &view, 1.0);
                let name = format!("cut-x{scale}.png");
                render_cut(
                    &dag,
                    &positions,
                    &selection,
                    Coloring::Cluster,
                    &camera,
                    &out.join(&name),
                    gpu,
                )?;
                report(&name, &selection);
            }
            // Close to one side, looking across: fine nearby, coarse far away.
            let c = fe_ref::glam_vec3(center[0], center[1], center[2]);
            let near = fe_ref::Camera {
                position: c + fe_ref::glam_vec3(1.15, 0.15, 0.35).normalize() * radius * 1.05,
                target: c - fe_ref::glam_vec3(0.6, 0.0, 0.0) * radius,
                up: fe_ref::glam_vec3(0.0, 1.0, 0.0),
                fov_y: 70f64.to_radians(),
            };
            let p = near.position;
            let view = fe_vgeo_build::select::View::new(
                [p.x as f32, p.y as f32, p.z as f32],
                480.0,
                near.fov_y as f32,
            );
            let selection = cut(&dag, &view, 1.0);
            render_cut(
                &dag,
                &positions,
                &selection,
                Coloring::Level,
                &near,
                &out.join("mixed.png"),
                gpu,
            )?;
            report("mixed.png", &selection);
            Ok(ExitCode::SUCCESS)
        }
        _ => Err("missing or unknown command".into()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// The SampleGame test models (imported meshes), when present.
    #[test]
    fn the_sample_game_models_build() {
        let content = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../projects/SampleGame/Content/Imported");
        for name in ["Helmet/Meshes/Helmet", "Suit/Meshes/Suit"] {
            let Some((positions, indices)) =
                crate::fmesh::load_fmesh(&content.join(format!("{name}.fmesh"))).ok()
            else {
                eprintln!("{name}: not available (Git LFS not pulled?), skipped");
                continue;
            };
            let settings = fe_vgeo_build::BuildSettings::default();
            let dag = fe_vgeo_build::build(&positions, &indices, &settings).expect("build");
            let problems = fe_vgeo_build::validate::check(&dag, &indices, &settings);
            assert!(problems.is_empty(), "{problems:#?}");
            eprintln!(
                "{name}: {} triangles, {} levels, {} clusters, root {} triangles, {:.2} s",
                indices.len() / 3,
                dag.levels.len(),
                dag.clusters.len(),
                dag.root_triangles(),
                dag.seconds
            );
            assert!(dag.root_triangles() < indices.len() / 3 / 8);
        }
    }
}
