use approx::assert_relative_eq;
use coordinate_systems::{Head, LeftCameraPixel};
use linear_algebra::{Isometry3, Orientation3, point, vector};
use nalgebra::Vector2;
use num_dual::{DualSVec64, jacobian};
use projection::{CameraMatrix, Error, Pinhole};

#[test]
fn jacobians_reject_singular_geometry() {
    let mut camera = CameraMatrix::<Head, LeftCameraPixel>::default();
    assert!(matches!(
        camera.projection_jacobian(point![1.0, 0.0, 0.0]),
        Err(Error::BehindCamera)
    ));
    assert!(matches!(
        camera.back_projection_jacobian(point![0.0, 0.0], 0.0),
        Err(Error::NotOnProjectionPlane)
    ));
    camera.intrinsic.focals.x = -1.0;
    let pixel = point![1.0, 0.0];
    assert!(matches!(
        camera.back_project_to_z(pixel, 1.0),
        Err(Error::InvalidProjection)
    ));
    assert!(matches!(
        camera.back_project_to_z_with_jacobian(pixel, 1.0),
        Err(Error::InvalidProjection)
    ));
}

#[test]
fn back_projection_holds_height_fixed() -> Result<(), Error> {
    let camera = CameraMatrix::<Head, LeftCameraPixel, f64>::new(
        Isometry3::from_parts(
            vector![0.1, -0.2, 0.5],
            Orientation3::from_euler_angles(0.2, -0.1, 0.3),
        ),
        Pinhole::new(Vector2::new(530.0, 460.0), point![320.0, 240.0]),
    );
    let f = DualSVec64::<2>::from_re;
    let dual = CameraMatrix::<Head, LeftCameraPixel, _>::new(
        Isometry3::from_parts(
            vector![f(0.1), f(-0.2), f(0.5)],
            Orientation3::from_euler_angles(f(0.2), f(-0.1), f(0.3)),
        ),
        Pinhole::new(Vector2::new(f(530.0), f(460.0)), point![f(320.0), f(240.0)]),
    );
    let pixel = point![560.0, 352.0];
    let z = 0.105;
    let (position, j) = camera.back_project_to_z_with_jacobian(pixel, z)?;
    let (_, reference) = jacobian(
        |p| {
            let point = dual
                .back_project_to_z(point![p.x, p.y], DualSVec64::from_re(z))
                .unwrap();
            Vector2::new(point.x(), point.y())
        },
        &pixel.inner.coords,
    );
    assert_eq!(position, camera.back_project_to_z(pixel, z)?);
    assert_relative_eq!(j, reference, epsilon = 1e-12);
    assert_eq!(camera.back_projection_jacobian(pixel, z)?, j);
    Ok(())
}
