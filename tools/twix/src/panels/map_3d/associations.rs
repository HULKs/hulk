use super::{
    CameraGeometry, Field, FieldMarkAssociations, Isometry3, Robot, Settings, ViewerData,
    convert_point, empty_mesh,
};
use bevy::{asset::RenderAssetUsages, mesh::PrimitiveTopology, prelude::*};

use linear_algebra::Point3;

#[derive(Component)]
pub(super) struct FieldMarkAssociationLines;

pub(super) fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let association_material = materials.add(StandardMaterial {
        base_color: Color::srgb(1.0, 0.1, 0.72),
        unlit: true,
        ..default()
    });
    commands.spawn((
        FieldMarkAssociationLines,
        Mesh3d(meshes.add(empty_mesh(PrimitiveTopology::LineList))),
        MeshMaterial3d(association_material),
        Transform::default(),
        Visibility::Hidden,
    ));
}

pub(super) fn update(
    data: Res<ViewerData>,
    settings: Res<Settings>,
    lines: Single<(&Mesh3d, &mut Visibility), With<FieldMarkAssociationLines>>,
    mut meshes: ResMut<Assets<Mesh>>,
) {
    if !data.is_changed() && !settings.is_changed() {
        return;
    }

    let (mesh, mut visibility) = lines.into_inner();
    let associations = data
        .field_mark_associations
        .as_ref()
        .map(|record| &record.value.inner);
    let (Some(associations), Some(camera), Some(robot_to_field)) = (
        associations.filter(|frame| !frame.associations.is_empty()),
        data.camera_geometry.as_ref(),
        data.localization,
    ) else {
        *visibility = Visibility::Hidden;
        return;
    };

    if data.is_changed() {
        meshes
            .insert(
                mesh.id(),
                field_mark_associations_mesh(associations, camera, robot_to_field),
            )
            .expect("field mark association mesh handle should be valid");
    }
    *visibility = if settings.associations {
        Visibility::Visible
    } else {
        Visibility::Hidden
    };
}

fn field_mark_associations_mesh(
    associations: &FieldMarkAssociations,
    camera: &CameraGeometry,
    robot_to_field: Isometry3<Robot, Field>,
) -> Mesh {
    let camera_to_field = robot_to_field * camera.robot_to_camera.inverse();
    let origin = camera_to_field.translation();
    let mut positions = Vec::with_capacity(associations.associations.len() * 10);

    for association in &associations.associations {
        let ray = camera_to_field * camera.intrinsics.bearing(association.detection);
        let depth = -origin.z() / ray.z();
        if !depth.is_finite() || depth <= 0.0 {
            continue;
        }
        let back_projected = origin + ray * depth;
        if !back_projected.inner.iter().all(|value| value.is_finite()) {
            continue;
        }
        let field_point = association.field_point;
        positions.push(field_point_position(back_projected));
        positions.push(field_point_position(field_point));
        add_field_cross(&mut positions, back_projected, 0.07);
        add_field_cross(&mut positions, field_point, 0.1);
    }

    let mut mesh = Mesh::new(PrimitiveTopology::LineList, RenderAssetUsages::RENDER_WORLD);
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh
}

fn add_field_cross(positions: &mut Vec<[f32; 3]>, point: Point3<Field>, size: f32) {
    let x = point.x();
    let y = point.y();
    let z = point.z();
    positions.push(field_position(x - size, y, z));
    positions.push(field_position(x + size, y, z));
    positions.push(field_position(x, y - size, z));
    positions.push(field_position(x, y + size, z));
}

fn field_point_position(point: Point3<Field>) -> [f32; 3] {
    field_position(point.x(), point.y(), point.z())
}

fn field_position(x: f32, y: f32, z: f32) -> [f32; 3] {
    (convert_point([x, y, z]) + Vec3::Y * 0.08).to_array()
}
