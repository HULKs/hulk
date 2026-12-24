use std::f32::consts::PI;

use bevy::prelude::*;
use types::field_dimensions::FieldDimensions;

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
