use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

use approx::assert_relative_eq;

use coordinate_systems::{Camera, Ground, Pixel, Robot};
use linear_algebra::{IntoTransform, Isometry3, Vector2, Vector3, point, vector};
use num_dual::Dual64;
use projection::{CameraMatrix, Pinhole};

#[test]
fn projection_differentiates_intrinsics_and_pose() {
    let zero = Dual64::from_re(0.0);
    let x = Dual64::from_re(2.0).derivative();
    let camera = CameraMatrix::<Ground, Pixel, Dual64>::new(
        Isometry3::from_translation(vector![x, zero, zero]),
        Pinhole::new(nalgebra::vector![x, x], point![zero, zero]),
    );
    // u(x) = x * (1 + x) / 2.
    let pixel = camera
        .project(point![Dual64::from_re(1.0), zero, Dual64::from_re(2.0)])
        .unwrap();
    assert_eq!(pixel.x().re, 3.0);
    assert_eq!(pixel.x().eps, 2.5);
}

fn camera<From>(
    focal_length: nalgebra::Vector2<f32>,
    optical_center: nalgebra::Point2<f32>,
    image_size: Vector2<Pixel>,
) -> CameraMatrix<From, Pixel> {
    CameraMatrix::new(
        Isometry3::identity(),
        Pinhole::from_normalized(focal_length, optical_center, image_size),
    )
}

fn pose<From>(camera_pitch: f32, position: Vector3<From>) -> Isometry3<From, Camera> {
    (nalgebra::Isometry3::rotation(nalgebra::Vector3::x() * -camera_pitch)
        * nalgebra::Isometry3::rotation(nalgebra::Vector3::y() * -FRAC_PI_2)
        * nalgebra::Isometry3::rotation(nalgebra::Vector3::x() * FRAC_PI_2)
        * nalgebra::Isometry3::from(-position.inner))
    .framed_transform()
}

#[test]
fn bearing_projects_back_to_pixel() {
    let camera_matrix = camera::<Ground>(
        nalgebra::vector![2.0, 2.0],
        nalgebra::point![1.0, 1.0],
        vector![640.0, 480.0],
    );

    let pixel = point![32.0, 42.0];
    let bearing = camera_matrix.bearing(pixel);

    assert_relative_eq!(camera_matrix.intrinsic.project(bearing).unwrap(), pixel);
}

#[test]
fn pinhole_default_center() {
    let camera_matrix = camera::<Ground>(
        nalgebra::vector![2.0, 2.0],
        nalgebra::point![1.0, 1.0],
        vector![1.0, 1.0],
    );

    assert_relative_eq!(
        camera_matrix
            .intrinsic
            .project(vector![0.0, 0.0, 1.0])
            .unwrap(),
        point![1.0, 1.0]
    );
}

#[test]
fn pinhole_default_top_left() {
    let camera_matrix = camera::<Ground>(
        nalgebra::vector![2.0, 2.0],
        nalgebra::point![1.0, 1.0],
        vector![1.0, 1.0],
    );

    assert_relative_eq!(
        camera_matrix
            .intrinsic
            .project(vector![-0.5, -0.5, 1.0])
            .unwrap(),
        point![0.0, 0.0]
    );
}

#[test]
fn pinhole_sample_camera_center() {
    let camera_matrix = camera::<Ground>(
        nalgebra::vector![0.95, 1.27],
        nalgebra::point![0.5, 0.5],
        vector![640.0, 480.0],
    );

    assert_relative_eq!(
        camera_matrix
            .intrinsic
            .project(vector![0.0, 0.0, 1.0])
            .unwrap(),
        point![320.0, 240.0]
    );
}

#[test]
fn pinhole_sample_camera_top_left() {
    let camera_matrix = camera::<Ground>(
        nalgebra::vector![0.95, 1.27],
        nalgebra::point![0.5, 0.5],
        vector![640.0, 480.0],
    );

    assert_relative_eq!(
        camera_matrix
            .intrinsic
            .project(vector![-0.5 / 0.95, -0.5 / 1.27, 1.0])
            .unwrap(),
        point![0.0, 0.0],
        epsilon = 0.0001
    );
}

#[test]
fn back_project_to_z_only_elevation() {
    let mut camera_matrix = camera::<Ground>(
        nalgebra::vector![2.0, 2.0],
        nalgebra::point![1.0, 1.0],
        vector![1.0, 1.0],
    );

    camera_matrix.extrinsic = pose(0.0, vector![0.0, 0.0, 0.5]);

    assert_relative_eq!(
        camera_matrix
            .back_project_to_z(point![1.0, 2.0], 0.25)
            .unwrap()
            .xy(),
        point![0.5, 0.0]
    );
}

#[test]
fn pixel_to_ground_from_center_circle() {
    let mut camera_matrix = camera::<Ground>(
        nalgebra::vector![0.95, 1.27],
        nalgebra::point![0.5, 0.5],
        vector![640.0, 480.0],
    );
    camera_matrix.extrinsic = pose(-1.2_f32.to_radians(), vector![0.0, 0.0, 0.54]);

    let goal_center = point![4.5, 0.0];
    assert_relative_eq!(
        camera_matrix.ground_to_pixel(goal_center).unwrap(),
        point![320.0, 300.23],
        epsilon = 0.01
    );
}

#[test]
fn back_project_to_z_pitch_45_degree_down() {
    let mut camera_matrix = camera::<Ground>(
        nalgebra::vector![2.0, 2.0],
        nalgebra::point![1.0, 1.0],
        vector![1.0, 1.0],
    );
    camera_matrix.extrinsic = pose(-FRAC_PI_4, vector![0.0, 0.0, 0.5]);

    assert_relative_eq!(
        camera_matrix
            .back_project_to_z(point![1.0, 1.0], 0.0)
            .unwrap()
            .xy(),
        point![0.5, 0.0],
        epsilon = 1.0e-6
    );
}

#[test]
fn back_project_to_z_pitch_45_degree_up() {
    let mut camera_matrix = camera::<Ground>(
        nalgebra::vector![2.0, 2.0],
        nalgebra::point![1.0, 1.0],
        vector![1.0, 1.0],
    );
    camera_matrix.extrinsic = pose(FRAC_PI_4, vector![0.0, 0.0, 0.5]);

    assert_relative_eq!(
        camera_matrix
            .back_project_to_z(point![1.0, 1.0], 1.0)
            .unwrap()
            .xy(),
        point![0.5, 0.0]
    );
}

#[test]
fn ground_to_pixel_only_elevation() {
    let mut camera_matrix = camera::<Ground>(
        nalgebra::vector![2.0, 2.0],
        nalgebra::point![0.5, 0.5],
        vector![1.0, 1.0],
    );
    camera_matrix.extrinsic = pose(0.0, vector![0.0, 0.0, 0.75]);

    assert_relative_eq!(
        camera_matrix.project(point![1.0, 0.0, 0.25]).unwrap(),
        point![0.5, 1.5],
        epsilon = 0.0001,
    );
}

#[test]
fn ground_to_pixel_pitch_45_degree_down() {
    let mut camera_matrix = camera::<Ground>(
        nalgebra::vector![1.0, 1.0],
        nalgebra::point![0.5, 0.5],
        vector![1.0, 1.0],
    );

    camera_matrix.extrinsic = pose(-FRAC_PI_4, vector![0.0, 0.0, 1.0]);

    assert_relative_eq!(
        camera_matrix.project(point![0.5, 0.0, 0.5]).unwrap(),
        point![0.5, 0.5]
    );
}

#[test]
fn robot_to_pixel_only_elevation() {
    let mut camera_matrix = camera::<Robot>(
        nalgebra::vector![2.0, 2.0],
        nalgebra::point![1.0, 1.0],
        vector![1.0, 1.0],
    );
    camera_matrix.extrinsic = pose(0.0, vector![0.0, 0.0, 0.75]);

    assert_relative_eq!(
        camera_matrix.project(point![1.0, 0.0, 0.25]).unwrap(),
        point![1.0, 2.0],
        epsilon = 0.0001,
    );
}

#[test]
fn robot_to_pixel_pitch_45_degree_down() {
    let mut camera_matrix = camera::<Robot>(
        nalgebra::vector![1.0, 1.0],
        nalgebra::point![0.5, 0.5],
        vector![1.0, 1.0],
    );
    camera_matrix.extrinsic = pose(-FRAC_PI_4, vector![0.0, 0.0, 1.0]);

    assert_relative_eq!(
        camera_matrix.project(point![0.5, 0.0, 0.5]).unwrap(),
        point![0.5, 0.5]
    );
}

#[test]
fn project_sphere_only_elevation() {
    let mut camera_matrix = camera::<Ground>(
        nalgebra::vector![1.0, 1.0],
        nalgebra::point![0.5, 0.5],
        vector![640.0, 480.0],
    );

    camera_matrix.extrinsic = pose(0.0, vector![0.0, 0.0, 0.5]);

    let (center, radius) = camera_matrix
        .project_sphere(point![0.9, 0.0, 0.05], 0.05, 480.0)
        .unwrap();
    assert_relative_eq!(center, point![320.0, 480.0], epsilon = 0.01);
    assert_relative_eq!(radius, 25.70, epsilon = 0.01);
}

#[test]
fn project_sphere_pitch_45_degree_down() {
    let mut camera_matrix = camera::<Ground>(
        nalgebra::vector![1.0, 1.0],
        nalgebra::point![0.5, 0.5],
        vector![640.0, 480.0],
    );

    camera_matrix.extrinsic = pose(-FRAC_PI_4, vector![0.0, 0.0, 0.5]);

    let (center, radius) = camera_matrix
        .project_sphere(point![0.15, 0.0, 0.05], 0.05, 480.0)
        .unwrap();
    assert_relative_eq!(center, point![320.0, 480.0], epsilon = 0.01);
    assert_relative_eq!(radius, 54.36, epsilon = 0.01);
}

#[test]
fn check_field_of_view_calculation() {
    // Reference calculation using normalized focal lengths.
    fn old_fov(focal_lengths: nalgebra::Vector2<f32>) -> nalgebra::Vector2<f32> {
        focal_lengths.map(|f| 2.0 * (0.5 / f).atan())
    }

    let focals = nalgebra::vector![0.63, 1.34];
    let image_size = vector![1.0, 1.0];
    let image_size_abs = vector![640.0, 480.0];

    let focals_scaled = image_size_abs
        .inner
        .zip_map(&focals, |dim, focal| dim * focal);

    assert_relative_eq!(
        old_fov(focals),
        Pinhole::<Pixel>::calculate_field_of_view(focals, image_size)
    );

    assert_relative_eq!(
        old_fov(focals),
        Pinhole::<Pixel>::calculate_field_of_view(focals_scaled, image_size_abs)
    );
}
