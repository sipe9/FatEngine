use std::f32::consts::{PI, TAU};

use super::*;
use crate::select::{View, cut_indices, projected_error, select};
use crate::validate::{check, closed_surface};

/// A UV sphere with texture seams: the seam column and the pole rows are duplicated vertices
/// (same position, different UVs in a real mesh). Closed once positions are welded.
fn uv_sphere(rings: u32, segments: u32, radius: f32) -> (Vec<[f32; 3]>, Vec<u32>) {
    let mut positions = Vec::new();
    for i in 0..=rings {
        for j in 0..=segments {
            let p = if i == 0 {
                [0.0, radius, 0.0]
            } else if i == rings {
                [0.0, -radius, 0.0]
            } else {
                let theta = PI * i as f32 / rings as f32;
                // The seam column repeats the first one exactly.
                let phi = TAU * (j % segments) as f32 / segments as f32;
                [
                    radius * theta.sin() * phi.cos(),
                    radius * theta.cos(),
                    radius * theta.sin() * phi.sin(),
                ]
            };
            positions.push(p);
        }
    }
    let v = |i: u32, j: u32| i * (segments + 1) + j;
    let mut indices = Vec::new();
    for i in 0..rings {
        for j in 0..segments {
            let (a, b, c, d) = (v(i, j), v(i + 1, j), v(i + 1, j + 1), v(i, j + 1));
            if i != 0 {
                indices.extend([a, d, c]);
            }
            if i != rings - 1 {
                indices.extend([a, c, b]);
            }
        }
    }
    orient_outward(&positions, &mut indices, [0.0; 3]);
    (positions, indices)
}

/// A torus with seams in both directions (genus 1).
fn torus(major: u32, minor: u32) -> (Vec<[f32; 3]>, Vec<u32>) {
    let (big, small) = (1.0f32, 0.35f32);
    let mut positions = Vec::new();
    for i in 0..=major {
        for j in 0..=minor {
            let u = TAU * (i % major) as f32 / major as f32;
            let w = TAU * (j % minor) as f32 / minor as f32;
            let r = big + small * w.cos();
            positions.push([r * u.cos(), small * w.sin(), r * u.sin()]);
        }
    }
    let v = |i: u32, j: u32| i * (minor + 1) + j;
    let mut indices = Vec::new();
    for i in 0..major {
        for j in 0..minor {
            let (a, b, c, d) = (v(i, j), v(i + 1, j), v(i + 1, j + 1), v(i, j + 1));
            let mut quad = [a, b, c, a, c, d];
            // Outward: away from the tube's center circle.
            let centroid =
                [0, 1, 2].map(|k| (positions[a as usize][k] + positions[c as usize][k]) * 0.5);
            let ring = {
                let len = (centroid[0] * centroid[0] + centroid[2] * centroid[2]).sqrt();
                [centroid[0] / len * big, 0.0, centroid[2] / len * big]
            };
            let n = normal(&positions, &quad[0..3]);
            let out = [0, 1, 2].map(|k| centroid[k] - ring[k]);
            if n[0] * out[0] + n[1] * out[1] + n[2] * out[2] < 0.0 {
                quad = [a, c, b, a, d, c];
            }
            indices.extend(quad);
        }
    }
    (positions, indices)
}

/// A bumpy open heightfield (boundary edges).
fn heightfield(n: u32) -> (Vec<[f32; 3]>, Vec<u32>) {
    let mut positions = Vec::new();
    for i in 0..=n {
        for j in 0..=n {
            let (x, z) = (i as f32 / n as f32, j as f32 / n as f32);
            positions.push([x, 0.05 * (x * 17.0).sin() * (z * 11.0).cos(), z]);
        }
    }
    let v = |i: u32, j: u32| i * (n + 1) + j;
    let mut indices = Vec::new();
    for i in 0..n {
        for j in 0..n {
            indices.extend([
                v(i, j),
                v(i, j + 1),
                v(i + 1, j + 1),
                v(i, j),
                v(i + 1, j + 1),
                v(i + 1, j),
            ]);
        }
    }
    (positions, indices)
}

fn normal(positions: &[[f32; 3]], t: &[u32]) -> [f32; 3] {
    let [a, b, c] = [t[0], t[1], t[2]].map(|i| positions[i as usize]);
    let e1 = [0, 1, 2].map(|k| b[k] - a[k]);
    let e2 = [0, 1, 2].map(|k| c[k] - a[k]);
    [
        e1[1] * e2[2] - e1[2] * e2[1],
        e1[2] * e2[0] - e1[0] * e2[2],
        e1[0] * e2[1] - e1[1] * e2[0],
    ]
}

fn orient_outward(positions: &[[f32; 3]], indices: &mut [u32], center: [f32; 3]) {
    for t in indices.as_chunks_mut::<3>().0.iter_mut() {
        let n = normal(positions, &t[..]);
        let p = positions[t[0] as usize];
        let out = [0, 1, 2].map(|k| p[k] - center[k]);
        if n[0] * out[0] + n[1] * out[1] + n[2] * out[2] < 0.0 {
            t.swap(1, 2);
        }
    }
}

fn views() -> Vec<View> {
    // Far, near one side (mixed levels across the mesh), and inside.
    [
        [0.0, 0.0, 40.0],
        [3.0, 0.5, 0.0],
        [0.0, 1.6, 0.4],
        [0.0, 0.0, 0.0],
    ]
    .map(|p| View::new(p, 1080.0, 1.0))
    .to_vec()
}

fn build_checked(positions: &[[f32; 3]], indices: &[u32]) -> ClusterDag {
    let settings = BuildSettings::default();
    let dag = build(positions, indices, &settings).expect("build");
    let problems = check(&dag, indices, &settings);
    assert!(problems.is_empty(), "{problems:#?}");
    dag
}

#[test]
fn the_source_meshes_are_closed() {
    let (p, i) = uv_sphere(48, 96, 1.0);
    closed_surface(&p, &i).expect("sphere");
    let (p, i) = torus(96, 48);
    closed_surface(&p, &i).expect("torus");
}

#[test]
fn a_sphere_builds_a_valid_dag_down_to_a_small_root() {
    let (positions, indices) = uv_sphere(64, 128, 1.0);
    let dag = build_checked(&positions, &indices);
    assert_eq!(dag.levels[0].triangles, indices.len() / 3);
    assert!(dag.levels.len() >= 5, "{:#?}", dag.levels);
    // Seams do not stop simplification: the root is a few clusters, not the seam lines.
    assert!(
        dag.root_triangles() <= 2 * 128,
        "root has {} triangles",
        dag.root_triangles()
    );
    // Each level roughly halves the triangle count.
    for pair in dag.levels.windows(2) {
        assert!(pair[1].triangles * 10 <= pair[0].triangles * 7, "{pair:?}");
    }
    // Errors grow towards the root.
    for pair in dag.levels.windows(2) {
        assert!(pair[1].max_error >= pair[0].max_error);
    }
    assert!(dag.levels.last().expect("levels").max_error > 0.0);
}

#[test]
fn every_cut_of_a_closed_mesh_is_closed() {
    for (name, (positions, indices)) in
        [("sphere", uv_sphere(48, 96, 1.0)), ("torus", torus(96, 48))]
    {
        let dag = build_checked(&positions, &indices);
        let mut mixed = false;
        for view in views() {
            for tau in [0.0, 0.25, 1.0, 4.0, 16.0, 128.0, f32::INFINITY] {
                let selection = select(&dag, &view, tau);
                let cut = cut_indices(&dag, &selection);
                closed_surface(&positions, &cut)
                    .unwrap_or_else(|e| panic!("{name} at τ {tau}, view {view:?}: {e}"));
                let mut levels: Vec<u32> = selection
                    .iter()
                    .map(|c| dag.clusters[*c as usize].level)
                    .collect();
                levels.sort_unstable();
                levels.dedup();
                mixed |= levels.len() > 1;
                if tau == 0.0 {
                    assert_eq!(
                        cut.len(),
                        indices.len(),
                        "{name}: τ 0 draws the source mesh"
                    );
                }
                if tau.is_infinite() {
                    assert_eq!(
                        cut.len() / 3,
                        dag.root_triangles(),
                        "{name}: τ ∞ draws the roots"
                    );
                }
            }
        }
        assert!(
            mixed,
            "{name}: some cut mixes levels (otherwise the test proves little)"
        );
    }
}

#[test]
fn projected_errors_are_monotonic_up_the_dag() {
    let (positions, indices) = torus(64, 32);
    let dag = build_checked(&positions, &indices);
    for view in views() {
        for c in &dag.clusters {
            assert!(projected_error(&c.lod, &view) <= projected_error(&c.parent_lod, &view));
        }
    }
}

#[test]
fn open_meshes_build_cuts_without_cracks() {
    let (positions, indices) = heightfield(80);
    let dag = build_checked(&positions, &indices);
    let view = View::new([0.1, 0.3, 0.1], 1080.0, 1.0);
    for tau in [0.5, 2.0, 8.0] {
        let cut = cut_indices(&dag, &select(&dag, &view, tau));
        // Interior edges stay paired: no edge is used twice in one direction.
        let remap = position_remap(&positions);
        let mut edges = std::collections::HashMap::new();
        for t in cut.as_chunks::<3>().0.iter() {
            for k in 0..3 {
                let e = (remap[t[k] as usize], remap[t[(k + 1) % 3] as usize]);
                *edges.entry(e).or_insert(0) += 1;
            }
        }
        assert!(
            edges.values().all(|n| *n == 1),
            "τ {tau}: an edge is duplicated"
        );
    }
}

#[test]
fn bad_input_is_rejected() {
    let (positions, mut indices) = uv_sphere(8, 16, 1.0);
    let settings = BuildSettings::default();
    indices.push(0);
    assert!(build(&positions, &indices, &settings).is_err());
    indices.truncate(indices.len() - 1);
    indices[0] = 10_000;
    assert!(
        build(&positions, &indices, &settings)
            .unwrap_err()
            .0
            .contains("out of range")
    );
    let odd = BuildSettings {
        max_triangles: 126,
        ..settings
    };
    assert!(build(&positions, &[0, 1, 2], &odd).is_err());
}

/// Two materials (northern and southern hemisphere): clusters hold one material, level 0
/// keeps every triangle's material, every cut is closed, and coarser cuts keep the
/// hemispheres apart (nearly every triangle on its material's side of the equator).
#[test]
fn materials_follow_their_triangles_at_every_level() {
    let (positions, indices) = uv_sphere(48, 96, 1.0);
    let materials: Vec<u32> = indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| {
            let y: f32 = t.iter().map(|i| positions[*i as usize][1]).sum();
            u32::from(y < 0.0)
        })
        .collect();
    let settings = BuildSettings::default();
    let dag = build_with_materials(&positions, &indices, &materials, &settings).expect("build");
    let problems = check(&dag, &indices, &settings);
    assert!(problems.is_empty(), "{problems:#?}");
    // Triangles compared with their smallest index first (the winding is kept).
    let canonical = |t: &[u32]| {
        let k = (0..3).min_by_key(|i| t[*i]).unwrap_or(0);
        [t[k], t[(k + 1) % 3], t[(k + 2) % 3]]
    };
    let material_of: std::collections::HashMap<[u32; 3], u32> = indices
        .as_chunks::<3>()
        .0
        .iter()
        .zip(&materials)
        .map(|(t, m)| (canonical(t), *m))
        .collect();
    for c in dag.clusters.iter().filter(|c| c.level == 0) {
        for t in c.indices.as_chunks::<3>().0 {
            assert_eq!(material_of[&canonical(t)], c.material);
        }
    }
    assert!(
        dag.levels.len() > 4,
        "it simplifies as before: {:?}",
        dag.levels
    );
    for view in views() {
        for tau in [0.0, 1.0, 4.0, 16.0, 128.0] {
            let selection = select(&dag, &view, tau);
            let flat = cut_indices(&dag, &selection);
            closed_surface(&positions, &flat)
                .unwrap_or_else(|e| panic!("τ {tau}, view {view:?}: {e}"));
            let (mut right, mut total) = (0usize, 0usize);
            for c in &selection {
                let c = &dag.clusters[*c as usize];
                for t in c.indices.as_chunks::<3>().0 {
                    let y: f32 = t.iter().map(|i| positions[*i as usize][1]).sum();
                    right += usize::from(u32::from(y < 0.0) == c.material);
                    total += 1;
                }
            }
            assert!(
                right * 100 >= total * 90,
                "τ {tau}, view {view:?}: {right} of {total} triangles on their material's side"
            );
        }
    }
}

/// A mesh with every stream, for cook tests.
struct Attributed {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    tangents: Vec<[f32; 4]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
    materials: Vec<u32>,
}

/// A sphere with every stream (normals, tangents, UVs) and two materials.
fn attributed_sphere() -> Attributed {
    let (positions, indices) = uv_sphere(48, 96, 1.0);
    let normals: Vec<[f32; 3]> = positions.to_vec();
    let tangents: Vec<[f32; 4]> = positions
        .iter()
        .map(|p| {
            let l = (p[0] * p[0] + p[2] * p[2]).sqrt();
            if l > 1e-6 {
                [-p[2] / l, 0.0, p[0] / l, 1.0]
            } else {
                [1.0, 0.0, 0.0, -1.0]
            }
        })
        .collect();
    let uvs: Vec<[f32; 2]> = (0..positions.len())
        .map(|k| [(k % 97) as f32 / 96.0, (k / 97) as f32 / 48.0])
        .collect();
    let materials: Vec<u32> = indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| u32::from(t.iter().map(|i| positions[*i as usize][1]).sum::<f32>() < 0.0))
        .collect();
    Attributed {
        positions,
        normals,
        tangents,
        uvs,
        indices,
        materials,
    }
}

fn lod_view(view: &View) -> fe_asset::vgeo::LodView {
    fe_asset::vgeo::LodView {
        position: view.position,
        projection_scale: view.projection_scale,
    }
}

#[test]
fn cooked_geometry_decodes_and_stays_crack_free_after_quantization() {
    let Attributed {
        positions,
        normals,
        tangents,
        uvs,
        indices,
        materials,
    } = attributed_sphere();
    let mesh = cook::SourceMesh {
        positions: &positions,
        normals: &normals,
        tangents: Some(&tangents),
        uv0: Some(&uvs),
        indices: &indices,
        materials: &materials,
    };
    let settings = cook::CookSettings::default();
    let cooked = cook::cook(&mesh, &settings).expect("cook");
    let vg = &cooked.vgeo;
    vg.validate(2).expect("valid");
    assert_eq!(vg.source_triangles as usize, indices.len() / 3);
    assert!(
        vg.root_pages >= 1
            && vg
                .pages
                .iter()
                .all(|p| p.bytes.len() <= fe_asset::vgeo::PAGE_SIZE)
    );
    // Every cluster decodes to the source attributes (positions on the grid).
    let mut decoded = Vec::new();
    for c in 0..vg.clusters.len() as u32 {
        let d = vg.decode_cluster(c).expect("decode");
        for p in &d.positions {
            for k in 0..3 {
                assert!(p[k] >= vg.origin[k] - vg.step && p[k] <= 1.0 + vg.step);
            }
        }
        let n: f32 = d
            .normals
            .iter()
            .map(|n| (n[0] * n[0] + n[1] * n[1] + n[2] * n[2] - 1.0).abs())
            .fold(0.0, f32::max);
        assert!(n < 1e-3, "unit normals");
        assert!(d.tangents.is_some() && d.uv0.is_some());
        decoded.push(d);
    }
    // Cuts of the decoded clusters are closed: shared vertices decode identically.
    for view in views() {
        for tau in [0.0, 1.0, 4.0, 16.0, 128.0, f32::INFINITY] {
            let flat = vg.select_flat(&lod_view(&view), tau);
            assert_eq!(
                flat,
                vg.select_bvh(&lod_view(&view), tau),
                "BVH = flat at τ {tau}"
            );
            let mut cut_positions = Vec::new();
            let mut cut_indices = Vec::new();
            for c in &flat {
                let d = &decoded[*c as usize];
                let base = cut_positions.len() as u32;
                cut_positions.extend_from_slice(&d.positions);
                cut_indices.extend(d.indices.iter().map(|i| base + i));
            }
            closed_surface(&cut_positions, &cut_indices)
                .unwrap_or_else(|e| panic!("decoded cut at τ {tau}, view {view:?}: {e}"));
        }
    }
    // The proxy: about 1/32 of the triangles, closed, both materials.
    let proxy_tris: usize = cooked.proxy.iter().map(|(_, l)| l.len() / 3).sum();
    assert!(
        proxy_tris <= indices.len() / 3 / 16,
        "{proxy_tris} proxy triangles"
    );
    assert_eq!(cooked.proxy.len(), 2);
    let all: Vec<u32> = cooked
        .proxy
        .iter()
        .flat_map(|(_, l)| l.iter().copied())
        .collect();
    closed_surface(&positions, &all).expect("closed proxy");
    // Deterministic.
    assert_eq!(
        cook::cook(&mesh, &settings).expect("again").vgeo,
        cooked.vgeo
    );
    eprintln!(
        "sphere: {} clusters, {} pages ({} root), {} bytes, BVH {} nodes, proxy {proxy_tris} triangles",
        vg.clusters.len(),
        vg.pages.len(),
        vg.root_pages,
        vg.pages.iter().map(|p| p.bytes.len()).sum::<usize>(),
        vg.bvh.len()
    );
}

/// A sphere whose seam column is computed as φ = 2π (not exactly φ = 0 in f32): bit-exact
/// welding leaves the seam open, but the cook snaps positions to its grid first, so every
/// decoded cut is closed.
#[test]
fn nearly_coincident_seams_weld_on_the_grid() {
    let (rings, segments) = (32u32, 64u32);
    let mut positions = Vec::new();
    for i in 0..=rings {
        for j in 0..=segments {
            let theta = PI * i as f32 / rings as f32;
            let phi = TAU * j as f32 / segments as f32;
            positions.push(if i == 0 {
                [0.0, 1.0, 0.0]
            } else if i == rings {
                [0.0, -1.0, 0.0]
            } else {
                [
                    theta.sin() * phi.cos(),
                    theta.cos(),
                    theta.sin() * phi.sin(),
                ]
            });
        }
    }
    let v = |i: u32, j: u32| i * (segments + 1) + j;
    let mut indices = Vec::new();
    for i in 0..rings {
        for j in 0..segments {
            if i != 0 {
                indices.extend([v(i, j), v(i, j + 1), v(i + 1, j + 1)]);
            }
            if i + 1 != rings {
                indices.extend([v(i, j), v(i + 1, j + 1), v(i + 1, j)]);
            }
        }
    }
    let mut seam = indices.clone();
    orient_outward(&positions, &mut seam, [0.0; 3]);
    assert!(
        closed_surface(&positions, &seam).is_err(),
        "the raw seam is open"
    );
    let normals = positions.clone();
    let materials = vec![0; seam.len() / 3];
    let cooked = cook::cook(
        &cook::SourceMesh {
            positions: &positions,
            normals: &normals,
            tangents: None,
            uv0: None,
            indices: &seam,
            materials: &materials,
        },
        &cook::CookSettings::default(),
    )
    .expect("cook");
    let vg = &cooked.vgeo;
    for view in views() {
        for tau in [0.0, 1.0, 8.0, f32::INFINITY] {
            let mut p = Vec::new();
            let mut t = Vec::new();
            for c in vg.select_flat(&lod_view(&view), tau) {
                let d = vg.decode_cluster(c).expect("decode");
                let base = p.len() as u32;
                p.extend_from_slice(&d.positions);
                t.extend(d.indices.iter().map(|i| base + i));
            }
            closed_surface(&p, &t).unwrap_or_else(|e| panic!("τ {tau}, view {view:?}: {e}"));
        }
    }
}
