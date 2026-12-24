//! Meshes assembled from many small parts, so that each costs a single draw call.
use bevy::{
    asset::RenderAssetUsages,
    gltf::gltf,
    mesh::{Indices, PrimitiveTopology},
    prelude::*,
};
use color_eyre::eyre::{Context, ContextCompat};

/// Vertices and triangles. Attributes that no part sets stay empty.
#[derive(Clone, Default)]
pub struct MeshParts {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub colors: Vec<Vec4>,
    pub uvs: Vec<Vec2>,
    pub indices: Vec<u32>,
}

impl MeshParts {
    /// Add triangles between the vertices that follow. Call it before adding those.
    pub fn triangles(&mut self, indices: impl IntoIterator<Item = u32>) {
        let base = self.positions.len() as u32;
        self.indices
            .extend(indices.into_iter().map(|index| base + index));
    }

    /// Add the shape of a glTF primitive.
    pub fn read(&mut self, primitive: &gltf::Primitive, blob: &[u8]) -> color_eyre::Result<()> {
        let reader = primitive.reader(|_| Some(blob));
        let indices = reader.read_indices().wrap_err("missing indices")?;
        self.triangles(indices.into_u32());
        let positions = reader.read_positions().wrap_err("missing positions")?;
        self.positions.extend(positions.map(Vec3::from));
        let normals = reader.read_normals().wrap_err("missing normals")?;
        self.normals.extend(normals.map(Vec3::from));
        Ok(())
    }

    /// The mesh for the GPU, without a copy that could be picked or changed.
    pub fn finish(self) -> Mesh {
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, self.positions)
        .with_inserted_indices(Indices::U32(self.indices));
        if !self.normals.is_empty() {
            mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals);
        }
        if !self.colors.is_empty() {
            mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, self.colors);
        }
        if !self.uvs.is_empty() {
            mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, self.uvs);
        }
        mesh
    }
}

/// Read a binary glTF file with its geometry.
pub fn read_glb(path: &std::path::Path) -> color_eyre::Result<(gltf::Document, Vec<u8>)> {
    let read = || -> color_eyre::Result<_> {
        let model = gltf::Gltf::from_slice(&std::fs::read(path)?)?;
        let blob = model.blob.wrap_err("the model has no geometry")?;
        Ok((model.document, blob))
    };
    read().wrap_err_with(|| format!("Cannot load {}. Check Git LFS assets.", path.display()))
}
