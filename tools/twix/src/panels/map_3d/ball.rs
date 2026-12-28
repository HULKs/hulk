use bevy::prelude::*;

use super::{Settings, ViewerData, convert_point};

#[derive(Component)]
pub(super) struct Ball;

pub(super) fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    commands.spawn((
        Ball,
        Mesh3d(meshes.add(Sphere::new(1.0))),
        MeshMaterial3d(materials.add(Color::WHITE)),
        Transform::default(),
        Visibility::Hidden,
    ));
}

pub(super) fn update(
    data: Res<ViewerData>,
    settings: Res<Settings>,
    ball: Single<(&mut Transform, &mut Visibility), With<Ball>>,
) {
    let (mut transform, mut visibility) = ball.into_inner();
    let (Some(ball), Some(dimensions)) = (&data.ball, &data.field_dimensions) else {
        *visibility = Visibility::Hidden;
        return;
    };
    let radius = dimensions.value.ball_radius;
    let position = convert_point([ball.ball_in_field.x(), ball.ball_in_field.y(), radius]);
    if !settings.ball || radius <= 0.0 || !position.is_finite() {
        *visibility = Visibility::Hidden;
        return;
    }
    *transform = Transform::from_translation(position).with_scale(Vec3::splat(radius));
    *visibility = Visibility::Visible;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::tests::sample;
    use linear_algebra::{Isometry2, point};
    use ros_z_debug::query::decode_record;
    use types::{field_dimensions::FieldDimensions, world_state::BallState};

    #[test]
    fn football_uses_recorded_field_position_and_radius_and_clears_when_absent() {
        let mut dimensions = FieldDimensions::SPL_2025;
        dimensions.ball_radius = 0.11;
        let sample = sample("field_dimensions", 1, 10, &dimensions);
        let dimensions = decode_record(&sample.record, &sample.topic).unwrap();
        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .insert_resource(Settings::default())
            .insert_resource(ViewerData {
                field_dimensions: Some(dimensions),
                ball: Some(BallState {
                    ball_in_field: point![2.0, -3.0],
                    ..BallState::new_at_center(Isometry2::identity())
                }),
                ..default()
            })
            .add_systems(Startup, setup)
            .add_systems(Update, update);
        app.update();
        let mut ball = app
            .world_mut()
            .query_filtered::<(&Transform, &Visibility), With<Ball>>();
        let (transform, visibility) = ball.single(app.world()).unwrap();
        assert_eq!(transform.translation, Vec3::new(2.0, 0.11, 3.0));
        assert_eq!(transform.scale, Vec3::splat(0.11));
        assert_eq!(*visibility, Visibility::Visible);
        app.world_mut().resource_mut::<ViewerData>().ball = None;
        app.update();
        let (_, visibility) = ball.single(app.world()).unwrap();
        assert_eq!(*visibility, Visibility::Hidden);
    }
}
