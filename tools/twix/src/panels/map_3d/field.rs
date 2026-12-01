use super::{FieldDimensions, Settings, ViewerData, convert_point};
use crate::panels::field_markings;
use bevy::{
    asset::RenderAssetUsages,
    mesh::{Indices, PrimitiveTopology},
    prelude::*,
};
use coordinate_systems::Field;
use linear_algebra::Point2;
use ros_z::pubsub::PublicationId;
use types::field_dimensions::{Half, Side};

#[derive(Component)]
pub(super) struct FieldPlane;

#[derive(Component)]
pub(super) struct FieldMarkings;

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
    let markings_material = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        unlit: true,
        cull_mode: None,
        ..default()
    });
    commands.spawn((
        FieldPlane,
        Mesh3d(meshes.add(field_mesh())),
        MeshMaterial3d(field_material),
        Transform::default(),
    ));
    let axis_length = 0.45;
    let axis_radius = 0.025;
    let axis_mesh = meshes.add(Cylinder::new(axis_radius, axis_length));
    // Raise the marker slightly so it doesn't overlap the white halfway line.
    let origin = Vec3::Y * (FieldMarkingMesh::HEIGHT + axis_radius + 0.005);
    commands
        .spawn((
            FieldMarkings,
            Mesh3d(meshes.add(field_markings_mesh(&FieldDimensions::SPL_2025))),
            MeshMaterial3d(markings_material),
            Transform::default(),
        ))
        .with_children(|markings| {
            for (field_axis, color) in [
                ([1.0, 0.0, 0.0], Color::srgb(1.0, 0.1, 0.1)),
                ([0.0, 1.0, 0.0], Color::srgb(0.2, 1.0, 0.1)),
                ([0.0, 0.0, 1.0], Color::srgb(0.1, 0.45, 1.0)),
            ] {
                let direction = convert_point(field_axis);
                markings.spawn((
                    Mesh3d(axis_mesh.clone()),
                    MeshMaterial3d(materials.add(StandardMaterial {
                        base_color: color,
                        unlit: true,
                        ..default()
                    })),
                    Transform::from_translation(origin + direction * (axis_length / 2.0))
                        .with_rotation(Quat::from_rotation_arc(Vec3::Y, direction)),
                ));
            }
        });
}

type FieldEntities = Or<(With<FieldPlane>, With<FieldMarkings>)>;

pub(super) fn update(
    data: Res<ViewerData>,
    settings: Res<Settings>,
    mut plane: Single<&mut Transform, With<FieldPlane>>,
    markings: Single<&Mesh3d, With<FieldMarkings>>,
    mut visibility: Query<&mut Visibility, FieldEntities>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut rendered: Local<Option<PublicationId>>,
) {
    let visible = if settings.field {
        Visibility::Visible
    } else {
        Visibility::Hidden
    };
    for mut visibility in &mut visibility {
        *visibility = visible;
    }
    if !settings.field {
        return;
    }

    let dimensions = data
        .field_dimensions
        .as_ref()
        .map(|record| record.value)
        .unwrap_or(FieldDimensions::SPL_2025);
    let length = dimensions.length + 2.0 * dimensions.border_strip_width;
    let width = dimensions.width + 2.0 * dimensions.border_strip_width;

    plane.scale = Vec3::new(length, 1.0, width);

    let publication = data
        .field_dimensions
        .as_ref()
        .map(|record| record.publication_id);
    if *rendered == publication {
        return;
    }
    *rendered = publication;
    meshes
        .insert(markings.id(), field_markings_mesh(&dimensions))
        .expect("field markings mesh handle should be valid");
}

fn field_markings_mesh(dimensions: &FieldDimensions) -> Mesh {
    let mut mesh = FieldMarkingMesh::default();
    let line_width = dimensions.line_width.max(0.001);
    let xy = |point: Point2<Field>| Vec2::new(point.x(), point.y());
    for [start, end] in field_markings::segments(dimensions) {
        mesh.add_segment(xy(start), xy(end), line_width);
    }
    for (center, radius, start, end) in field_markings::arcs(dimensions) {
        mesh.add_arc(xy(center), radius, start, end, line_width);
    }

    for half in [Half::Own, Half::Opponent] {
        for side in [Side::Left, Side::Right] {
            mesh.add_disk(
                xy(dimensions.goal_post(half, side)),
                dimensions.goal_post_diameter / 2.0,
            );
        }
    }

    mesh.finish()
}

#[derive(Default)]
struct FieldMarkingMesh {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
}

impl FieldMarkingMesh {
    const HEIGHT: f32 = 0.025;

    fn add_segment(&mut self, start: Vec2, end: Vec2, width: f32) {
        let delta = end - start;
        let length = delta.length();
        if !length.is_finite() || length <= f32::EPSILON {
            return;
        }

        let offset = delta.perp() / length * (width / 2.0);
        self.add_face([start - offset, end - offset, end + offset, start + offset]);
    }

    fn add_arc(&mut self, center: Vec2, radius: f32, start: f32, end: f32, width: f32) {
        if !radius.is_finite() || radius <= 0.0 {
            return;
        }

        let half_width = width / 2.0;
        let inner_radius = (radius - half_width).max(0.0);
        let outer_radius = radius + half_width;
        let segments = ((radius * (end - start).abs()) / 0.05).ceil() as usize;
        for [a, b] in arc_directions(start, end, segments.clamp(8, 96)) {
            self.add_face([
                center + a * inner_radius,
                center + b * inner_radius,
                center + b * outer_radius,
                center + a * outer_radius,
            ]);
        }
    }

    fn add_disk(&mut self, center: Vec2, radius: f32) {
        if !radius.is_finite() || radius <= 0.0 {
            return;
        }

        for [a, b] in arc_directions(0.0, std::f32::consts::TAU, 32) {
            self.add_face([center, center + b * radius, center + a * radius]);
        }
    }

    fn add_face<const N: usize>(&mut self, points: [Vec2; N]) {
        if !points.iter().all(|point| point.is_finite()) {
            return;
        }
        let base = self.positions.len() as u32;
        self.positions
            .extend(points.map(|point| [point.x, Self::HEIGHT, -point.y]));
        for index in 2..N as u32 {
            self.indices
                .extend_from_slice(&[base, base + index - 1, base + index]);
        }
    }

    fn finish(self) -> Mesh {
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        let count = self.positions.len();
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, self.positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![Vec3::Y.to_array(); count]);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0, 0.0]; count]);
        mesh.insert_indices(Indices::U32(self.indices));
        mesh
    }
}

fn arc_directions(start: f32, end: f32, segments: usize) -> impl Iterator<Item = [Vec2; 2]> {
    let direction = move |i| Vec2::from_angle(start + (end - start) * i as f32 / segments as f32);
    (0..segments).map(move |i| [direction(i), direction(i + 1)])
}

fn field_mesh() -> Mesh {
    let mut mesh = Plane3d::default().mesh().size(1.0, 1.0).build();
    mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
    mesh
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
