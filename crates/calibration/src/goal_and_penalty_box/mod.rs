mod lines;

pub use lines::{LineType, Measurement, Residuals};

#[cfg(test)]
mod tests {
    use approx::assert_relative_eq;
    use coordinate_systems::{Ground, LeftCameraPixel};
    use levenberg_marquardt::LevenbergMarquardt;
    use linear_algebra::{Isometry2, Isometry3, Rotation3, point, vector};
    use projection::{CameraMatrix, Pinhole};
    use types::field_dimensions::{FieldDimensions, Half};

    use crate::{corrections::Corrections, problem::CalibrationProblem};

    use super::{LineType, Measurement, Residuals};

    #[test]
    fn recovers_camera_rotation() -> Result<(), projection::Error> {
        let camera_matrix = CameraMatrix::<Ground, LeftCameraPixel>::new(
            Isometry3::from_translation(vector![-3.0, 0.0, 5.0]),
            Pinhole::new(nalgebra::vector![400.0, 400.0], point![320.0, 240.0]),
        );
        let rotation = Rotation3::from_euler_angles(0.03, -0.02, 0.04);
        let observed = CameraMatrix::<Ground, LeftCameraPixel>::new(
            rotation * camera_matrix.extrinsic,
            camera_matrix.intrinsic,
        );
        let field_to_ground = Isometry2::identity();
        let field_dimensions = FieldDimensions::SPL_2025;
        let mut measurements = Vec::new();
        for line_type in [
            LineType::Goal,
            LineType::LeftGoalArea,
            LineType::RightGoalArea,
        ] {
            let line_segment = line_type
                .line_segment(&field_dimensions, Half::Opponent)
                .try_map(|point| observed.ground_to_pixel(field_to_ground * point))?;
            measurements.push(Measurement {
                line_type,
                line_segment,
                camera_matrix,
                field_to_ground,
            });
        }
        let problem = CalibrationProblem::<Residuals>::new(
            Corrections::default(),
            measurements,
            field_dimensions,
        );
        let (result, report) = LevenbergMarquardt::new().minimize(problem);
        assert!(report.termination.was_successful(), "{report:?}");
        assert_relative_eq!(
            result.get_corrections().correction_in_camera,
            rotation.inner.to_rotation_matrix(),
            epsilon = 1e-4
        );
        Ok(())
    }
}
