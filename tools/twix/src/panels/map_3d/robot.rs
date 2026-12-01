use super::convert_point;
use bevy::{asset::RenderAssetUsages, mesh::PrimitiveTopology, prelude::*};

fn load_binary_stl(bytes: &[u8]) -> Result<Mesh, String> {
    let (count, records) = bytes
        .get(80..)
        .and_then(|bytes| bytes.split_first_chunk::<4>())
        .ok_or("file is too short to be a binary STL")?;
    let triangle_count = u32::from_le_bytes(*count) as usize;
    let (triangles, _) = records.as_chunks::<50>();
    if triangles.len() < triangle_count {
        return Err(format!(
            "expected {triangle_count} triangles, got {}",
            triangles.len()
        ));
    }

    let mut positions = Vec::with_capacity(triangle_count * 3);
    let mut normals = Vec::with_capacity(triangle_count * 3);

    for record in triangles.iter().take(triangle_count) {
        let (floats, _) = record.as_chunks::<4>();
        let vector =
            |i: usize| convert_point([i, i + 1, i + 2].map(|j| f32::from_le_bytes(floats[j])));
        let triangle = [3, 6, 9].map(vector);
        let [a, b, c] = triangle;
        let normal = vector(0)
            .try_normalize()
            .unwrap_or_else(|| (b - a).cross(c - a).normalize_or_zero());

        positions.extend(triangle.map(|vertex| vertex.to_array()));
        normals.extend([normal.to_array(); 3]);
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0, 0.0]; triangle_count * 3]);
    Ok(mesh)
}
