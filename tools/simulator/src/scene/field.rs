use std::f32::consts::PI;

use bevy::prelude::*;
use types::field_dimensions::FieldDimensions;

use super::{goal, visual::ObjectVisualAssets};
use crate::team::Team;

pub struct FieldPlugin;

impl Plugin for FieldPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins((
            super::stadium::StadiumPlugin,
            super::turf::TurfPlugin,
            super::net::NetPlugin,
        ))
        .add_systems(crate::MatchStart, spawn_goals);
    }
}

fn spawn_goals(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    assets: Res<ObjectVisualAssets>,
    team: Res<Team>,
) {
    for transform in goal_transforms(&team.configuration().field.dimensions) {
        goal::spawn(&mut commands, &mut meshes, &assets.goal, transform);
    }
}

pub(crate) fn goal_transforms(dimensions: &FieldDimensions) -> [Transform; 2] {
    let half_length = dimensions.length / 2.0;
    [
        Transform::from_xyz(-half_length, 0.0, 0.0),
        Transform::from_xyz(half_length, 0.0, 0.0).with_rotation(Quat::from_rotation_y(PI)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goals_are_placed_on_goal_lines_and_face_outward() {
        let [negative, positive] = goal_transforms(&FieldDimensions::SPL_2025);

        assert_eq!(negative.translation, Vec3::new(-4.5, 0.0, 0.0));
        assert_eq!(positive.translation, Vec3::new(4.5, 0.0, 0.0));
        assert!(
            (negative.rotation * Vec3::NEG_X).abs_diff_eq(Vec3::NEG_X, 1e-6),
            "negative-X goal net should extend toward negative X"
        );
        assert!(
            (positive.rotation * Vec3::NEG_X).abs_diff_eq(Vec3::X, 1e-6),
            "positive-X goal net should extend toward positive X"
        );
    }
}
