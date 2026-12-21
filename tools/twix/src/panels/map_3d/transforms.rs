use super::ViewerData;
use bevy::{asset::RenderAssetUsages, mesh::PrimitiveTopology, prelude::*};

pub(super) fn robot_to_display(data: &ViewerData) -> Option<nalgebra::Isometry3<f32>> {
    data.localization.map(|robot_to_field| robot_to_field.inner)
}

pub(super) fn empty_mesh(topology: PrimitiveTopology) -> Mesh {
    let mut mesh = Mesh::new(topology, RenderAssetUsages::RENDER_WORLD);
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, Vec::<[f32; 3]>::new());
    mesh
}

pub(super) fn transform_from_isometry(isometry: nalgebra::Isometry3<f32>) -> Transform {
    let q = isometry.rotation.quaternion();
    Transform::from_translation(convert_point(isometry.translation.vector.into()))
        .with_rotation(Quat::from_xyzw(q.i, q.k, -q.j, q.w))
}

pub(super) fn convert_point([x, y, z]: [f32; 3]) -> Vec3 {
    Vec3::new(x, z, -y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nalgebra::{Point3, Vector3};

    #[test]
    fn basis_conversion_preserves_transformed_points() {
        let pose =
            nalgebra::Isometry3::new(Vector3::new(1.0, 2.0, 3.0), Vector3::new(0.2, -0.4, 0.8));
        let point = Point3::new(0.5, -2.0, 4.0);
        let expected = convert_point((pose * point).coords.into());
        let actual =
            transform_from_isometry(pose).transform_point(convert_point(point.coords.into()));
        assert!((actual - expected).length() < 1e-5);
        assert_eq!(convert_point([1.0, 2.0, 3.0]), Vec3::new(1.0, 3.0, -2.0));
    }
}
