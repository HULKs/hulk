use super::{FieldDimensions, Settings, ViewerData};
use bevy::{asset::RenderAssetUsages, prelude::*};

#[derive(Component)]
pub(super) struct FieldPlane;

pub(super) fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let field_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.04, 0.34, 0.13),
        perceptual_roughness: 0.95,
        ..default()
    });
    commands.spawn((
        FieldPlane,
        Mesh3d(meshes.add(field_mesh())),
        MeshMaterial3d(field_material),
        Transform::default(),
    ));
}
pub(super) fn update_field_plane(
    data: Res<ViewerData>,
    mut field: Single<&mut Transform, With<FieldPlane>>,
) {
    let dimensions = data
        .field_dimensions
        .as_ref()
        .map(|record| record.value)
        .unwrap_or(FieldDimensions::SPL_2025);
    let length = dimensions.length + 2.0 * dimensions.border_strip_width;
    let width = dimensions.width + 2.0 * dimensions.border_strip_width;

    field.scale = Vec3::new(length, 1.0, width);
}

fn field_mesh() -> Mesh {
    let mut mesh = Plane3d::default().mesh().size(1.0, 1.0).build();
    mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
    mesh
}

pub(super) fn visibility(
    settings: Res<Settings>,
    mut plane: Single<&mut Visibility, With<FieldPlane>>,
) {
    **plane = if settings.field {
        Visibility::Visible
    } else {
        Visibility::Hidden
    };
}
