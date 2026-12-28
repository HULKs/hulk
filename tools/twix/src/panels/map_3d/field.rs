use super::{FieldDimensions, Settings, ViewerData, convert_point};
use crate::panels::field_markings;
use bevy::{
    asset::uuid_handle,
    mesh::CylinderAnchor,
    pbr::{ExtendedMaterial, MaterialExtension},
    prelude::*,
    render::render_resource::AsBindGroup,
    shader::ShaderRef,
};
use ros_z::pubsub::PublicationId;
use types::field_dimensions::{Half, Side};

const SHADER: Handle<Shader> = uuid_handle!("d05001ab-578c-4947-bc06-38c346ca4c83");
type FieldMaterial = ExtendedMaterial<StandardMaterial, Markings>;

pub(super) fn plugin(app: &mut App) {
    let source = concat!(
        include_str!("field.wesl"),
        "\n",
        include_str!("../field_markings.wgsl")
    );
    app.world_mut()
        .resource_mut::<Assets<Shader>>()
        .insert(SHADER.id(), Shader::from_wesl(source, "field.wesl"))
        .expect("UUID shader handles are always valid");
    app.add_plugins(MaterialPlugin::<FieldMaterial>::default())
        .add_systems(Startup, setup)
        .add_systems(Update, update);
}

#[derive(Asset, TypePath, AsBindGroup, Clone, Debug)]
struct Markings {
    #[uniform(100)]
    half_size: Vec2,
    #[uniform(100)]
    center_radius: f32,
    #[uniform(100)]
    corner_radius: f32,
    #[uniform(100)]
    goal_post: Vec2,
    #[uniform(100)]
    post_radius: f32,
    #[uniform(100)]
    half_width: f32,
    #[uniform(100)]
    segments: [Vec4; 21],
}

impl MaterialExtension for Markings {
    fn fragment_shader() -> ShaderRef {
        SHADER.into()
    }
}

impl Markings {
    fn new(d: &FieldDimensions) -> Option<Self> {
        let post = d.goal_post(Half::Opponent, Side::Left);
        let mut segments = [Vec4::ZERO; 21];
        for (index, [a, b]) in field_markings::segments(d).enumerate() {
            segments[index] = Vec4::new(a.x(), a.y(), b.x(), b.y());
        }
        if !segments.iter().all(|s| s.is_finite())
            || !post.y().is_finite()
            || !d.center_circle_diameter.is_finite()
            || !d.corner_arc_radius.is_finite()
            || !d.goal_post_diameter.is_finite()
            || !d.line_width.is_finite()
        {
            return None;
        }
        Some(Self {
            half_size: Vec2::new(d.length, d.width) / 2.0,
            center_radius: d.center_circle_diameter / 2.0,
            corner_radius: d.corner_arc_radius,
            goal_post: Vec2::new(post.x(), post.y()).abs(),
            post_radius: d.goal_post_diameter.max(0.0) / 2.0,
            half_width: d.line_width.max(0.001) / 2.0,
            segments,
        })
    }
}

#[derive(Component)]
struct FieldRoot;

fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut fields: ResMut<Assets<FieldMaterial>>,
) {
    let dimensions = FieldDimensions::SPL_2025;
    let root = commands
        .spawn((FieldRoot, Transform::default(), Visibility::default()))
        .id();
    commands.spawn((
        ChildOf(root),
        Mesh3d(meshes.add(Plane3d::default().mesh().size(1.0, 1.0))),
        MeshMaterial3d(fields.add(FieldMaterial {
            base: StandardMaterial {
                base_color: Color::srgb(0.04, 0.34, 0.13),
                perceptual_roughness: 0.95,
                ..default()
            },
            extension: Markings::new(&dimensions).expect("valid SPL field"),
        })),
        Transform::from_scale(plane_scale(&dimensions)),
    ));

    let axis_radius = 0.025;
    let axis_mesh = meshes.add(
        Cylinder::new(axis_radius, 0.45)
            .mesh()
            .anchor(CylinderAnchor::Bottom),
    );
    let origin = Vec3::Y * (axis_radius + 0.005);
    for (axis, base_color) in [
        (Vec3::X, Color::srgb(1.0, 0.1, 0.1)),
        (Vec3::Y, Color::srgb(0.2, 1.0, 0.1)),
        (Vec3::Z, Color::srgb(0.1, 0.45, 1.0)),
    ] {
        commands.spawn((
            ChildOf(root),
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

fn update(
    data: Res<ViewerData>,
    settings: Res<Settings>,
    mut visibility: Single<&mut Visibility, With<FieldRoot>>,
    plane: Single<(&mut Transform, &MeshMaterial3d<FieldMaterial>)>,
    mut fields: ResMut<Assets<FieldMaterial>>,
    mut rendered: Local<Option<PublicationId>>,
) {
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
    *rendered = publication;
    let dimensions = record
        .map(|record| record.value)
        .unwrap_or(FieldDimensions::SPL_2025);
    let scale = plane_scale(&dimensions);
    if !scale.is_finite() || scale.min_element() <= 0.0 {
        return;
    }
    let (mut transform, material) = plane.into_inner();
    if let Some(markings) = Markings::new(&dimensions)
        && let Some(mut field) = fields.get_mut(&material.0)
    {
        transform.scale = scale;
        field.extension = markings;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markings_stay_finite_with_corners_and_invalid_dimensions() {
        let mut dimensions = FieldDimensions::SPL_2025;
        let markings = Markings::new(&dimensions).unwrap();
        assert_eq!(
            field_markings::segments(&dimensions).count(),
            markings.segments.len()
        );
        dimensions.corner_arc_radius = 0.5;
        assert_eq!(Markings::new(&dimensions).unwrap().corner_radius, 0.5);
        dimensions.corner_arc_radius = f32::INFINITY;
        assert!(Markings::new(&dimensions).is_none());
        dimensions.corner_arc_radius = 0.0;
        dimensions.length = f32::NAN;
        assert!(Markings::new(&dimensions).is_none());
    }
}
