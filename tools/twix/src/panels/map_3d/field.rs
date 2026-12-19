use super::{FieldDimensions, Settings, ViewerData, convert_point};
use crate::panels::field_markings;
use bevy::{
    asset::RenderAssetUsages,
    mesh::{CylinderAnchor, Indices, PrimitiveTopology},
    prelude::*,
};
use coordinate_systems::Field;
use linear_algebra::Point2;
use ros_z::pubsub::PublicationId;
use std::f32::consts::TAU;
use types::field_dimensions::{Half, Side};

const MARKING_HEIGHT: f32 = 0.025;

#[derive(Component)]
pub(super) struct FieldPlane;

#[derive(Component)]
pub(super) struct FieldMarkings;

pub(super) fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let dimensions = FieldDimensions::SPL_2025;
    let markings = commands
        .spawn((
            FieldMarkings,
            Mesh3d(meshes.add(field_markings_mesh(&dimensions))),
            MeshMaterial3d(materials.add(StandardMaterial {
                unlit: true,
                cull_mode: None,
                ..default()
            })),
        ))
        .id();
    commands.spawn((
        ChildOf(markings),
        FieldPlane,
        Mesh3d(meshes.add(Plane3d::default().mesh().size(1.0, 1.0))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::srgb(0.04, 0.34, 0.13),
            perceptual_roughness: 0.95,
            ..default()
        })),
        Transform::from_scale(plane_scale(&dimensions)),
    ));

    let axis_radius = 0.025;
    let axis_mesh = meshes.add(
        Cylinder::new(axis_radius, 0.45)
            .mesh()
            .anchor(CylinderAnchor::Bottom),
    );
    // Raise the marker slightly so it doesn't overlap the white halfway line.
    let origin = Vec3::Y * (MARKING_HEIGHT + axis_radius + 0.005);
    for (axis, base_color) in [
        (Vec3::X, Color::srgb(1.0, 0.1, 0.1)),
        (Vec3::Y, Color::srgb(0.2, 1.0, 0.1)),
        (Vec3::Z, Color::srgb(0.1, 0.45, 1.0)),
    ] {
        commands.spawn((
            ChildOf(markings),
            Mesh3d(axis_mesh.clone()),
            MeshMaterial3d(materials.add(StandardMaterial {
                base_color,
                unlit: true,
                ..default()
            })),
            Transform::from_translation(origin)
                .with_rotation(Quat::from_rotation_arc(Vec3::Y, convert_point(axis.into()))),
        ));
    }
}

fn plane_scale(dimensions: &FieldDimensions) -> Vec3 {
    let border = 2.0 * dimensions.border_strip_width;
    Vec3::new(dimensions.length + border, 1.0, dimensions.width + border)
}

pub(super) fn update(
    data: Res<ViewerData>,
    settings: Res<Settings>,
    mut plane: Single<&mut Transform, With<FieldPlane>>,
    markings: Single<(&Mesh3d, &mut Visibility), With<FieldMarkings>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut rendered: Local<Option<PublicationId>>,
) {
    let (mesh, mut visibility) = markings.into_inner();
    visibility.set_if_neq(if settings.field {
        Visibility::Visible
    } else {
        Visibility::Hidden
    });
    let record = data.field_dimensions.as_ref();
    let publication = record.map(|record| record.publication_id);
    if !settings.field || *rendered == publication {
        return;
    }

    let dimensions = record
        .map(|record| record.value)
        .unwrap_or(FieldDimensions::SPL_2025);
    *rendered = publication;
    let scale = plane_scale(&dimensions);
    if !scale.is_finite() || scale.min_element() <= 0.0 {
        return;
    }
    plane.scale = scale;
    meshes
        .insert(mesh.id(), field_markings_mesh(&dimensions))
        .expect("field markings mesh handle should be valid");
}

fn field_markings_mesh(dimensions: &FieldDimensions) -> Mesh {
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    let mut face = |points: &[Vec2]| {
        if !points.iter().all(|point| point.is_finite()) {
            return;
        }
        let base = positions.len() as u32;
        positions.extend(points.iter().map(|p| [p.x, MARKING_HEIGHT, -p.y]));
        for i in 2..points.len() as u32 {
            indices.extend([base, base + i - 1, base + i]);
        }
    };

    let xy = |point: Point2<Field>| Vec2::new(point.x(), point.y());
    let half_width = dimensions.line_width.max(0.001) / 2.0;
    for [start, end] in field_markings::segments(dimensions) {
        let (start, end) = (xy(start), xy(end));
        let Some(direction) = (end - start).try_normalize() else {
            continue;
        };
        let offset = direction.perp() * half_width;
        face(&[start - offset, end - offset, end + offset, start + offset]);
    }

    for (center, radius, start, end) in field_markings::arcs(dimensions) {
        if !radius.is_finite() || radius <= 0.0 {
            continue;
        }
        let center = xy(center);
        let inner = (radius - half_width).max(0.0);
        let outer = radius + half_width;
        let sweep = end - start;
        let segments = (radius * sweep.abs() / 0.05).ceil().clamp(8.0, 96.0) as usize;
        let mut previous = Vec2::from_angle(start);
        for i in 1..=segments {
            let next = Vec2::from_angle(start + sweep * i as f32 / segments as f32);
            face(&[
                center + previous * inner,
                center + previous * outer,
                center + next * outer,
                center + next * inner,
            ]);
            previous = next;
        }
    }

    let radius = dimensions.goal_post_diameter / 2.0;
    if radius.is_finite() && radius > 0.0 {
        let rim: [Vec2; 32] =
            std::array::from_fn(|i| Vec2::from_angle(TAU * i as f32 / 32.0) * radius);
        for half in [Half::Own, Half::Opponent] {
            for side in [Side::Left, Side::Right] {
                let center = xy(dimensions.goal_post(half, side));
                face(&rim.map(|offset| center + offset));
            }
        }
    }

    let count = positions.len();
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![Vec3::Y.to_array(); count])
    .with_inserted_indices(Indices::U32(indices))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markings_stay_finite_with_corners_and_invalid_dimensions() {
        for dimensions in [
            FieldDimensions::SPL_2025,
            FieldDimensions {
                corner_arc_radius: 0.5,
                ..FieldDimensions::SPL_2025
            },
            FieldDimensions {
                length: f32::NAN,
                corner_arc_radius: f32::INFINITY,
                ..FieldDimensions::SPL_2025
            },
        ] {
            let mesh = field_markings_mesh(&dimensions);
            let positions = mesh
                .attribute(Mesh::ATTRIBUTE_POSITION)
                .unwrap()
                .as_float3()
                .unwrap();
            assert!(!positions.is_empty());
            assert!(positions.iter().flatten().all(|value| value.is_finite()));
        }
    }
}
