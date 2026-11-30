//! Reading imported meshes (`.fmesh` and its bulk sidecar).

use std::path::Path;

use fe_cook::imported::{MeshData, MeshSource, parse};

/// Positions and triangles of an imported mesh.
pub fn load_fmesh(path: &Path) -> Result<(Vec<[f32; 3]>, Vec<u32>), String> {
    let (data, _) = load_full(path)?;
    Ok((data.positions, data.indices))
}

/// Every stream of an imported mesh, and each triangle's material (submesh index).
pub fn load_full(path: &Path) -> Result<(MeshData, Vec<u32>), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mesh: MeshSource = parse(&text, path).map_err(|e| e.to_string())?;
    mesh.validate()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let bulk_ref = &mesh.bulk[0];
    let bulk_path = path.with_file_name(&bulk_ref.file);
    let bytes = std::fs::read(&bulk_path).map_err(|e| format!("{}: {e}", bulk_path.display()))?;
    fe_cook::bulk::verify(bulk_ref, &bytes).map_err(|e| format!("{}: {e}", bulk_path.display()))?;
    let data = mesh
        .decode(&bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut materials = vec![0u32; data.indices.len() / 3];
    for (m, sub) in mesh.submeshes.iter().enumerate() {
        let first = sub.first_index as usize / 3;
        for t in &mut materials[first..first + sub.index_count as usize / 3] {
            *t = m as u32;
        }
    }
    Ok((data, materials))
}
