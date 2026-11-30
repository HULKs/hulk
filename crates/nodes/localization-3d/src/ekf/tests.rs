use super::state::*;
use crate::test_support::{accelerometer, image, parameters};

use super::alignment::Projection;
use booster::ImuState;
use linear_algebra::{IntoTransform, Isometry2, point, vector};
use nalgebra::Matrix4;
use nalgebra::{Isometry3, Matrix2, Matrix6, SMatrix, SVector, Vector2, Vector3};
use ros_z::time::Time;
use types::{
    camera_geometry::CameraGeometry, odometry::KinematicOdometryDelta,
    visual_odometry::VisualOdometer,
};
use types::{visual_localization::VisualAssociationSource, visual_odometry::VisualOdometryDelta};

fn ms(value: i64) -> Time {
    Time::from_nanos(value * 1_000_000)
}

fn filter(pose: Isometry3<f64>) -> State {
    let mut p = parameters();
    p.accelerometer = Some(accelerometer());
    State::new(ms(0), pose.framed_transform(), &p)
}

fn rest() -> ImuState {
    ImuState {
        linear_acceleration: vector![0., 0., 9.81],
        ..Default::default()
    }
}

fn camera_sample(t: i64, previous: i64, epoch: u64, delta: Isometry3<f64>) -> VisualOdometer {
    VisualOdometer {
        time: ms(t),
        epoch,
        delta: Some(VisualOdometryDelta {
            previous_time: ms(previous),
            current_left_camera_to_previous_left_camera: delta.cast(),
        }),
        current_left_camera_to_visual_odometer: Isometry3::identity(),
    }
}

fn kinematic(t: i64, prev: i64) -> KinematicOdometryDelta {
    KinematicOdometryDelta {
        time: ms(t),
        previous_time: ms(prev),
        current_to_previous: Isometry2::identity(),
    }
}

#[test]
fn held_imu_transition_matches_invariant_perturbations() {
    let pose = Isometry3::new(Vector3::new(1., -2., 0.5), Vector3::new(-0.2, 0.3, 1.1));
    let mut sensor = accelerometer();
    sensor.position = vector![0.1, -0.2, 0.05];
    for configuration in [Some(sensor), None] {
        let mut state = filter(pose);
        state.accelerometer = configuration;
        check_held_transition(state);
    }
}

fn check_held_transition(mut state: State) {
    state.velocity.inner.fill(0.4);
    let imu = ImuState {
        angular_velocity: vector![0.4, -0.5, 1.4],
        linear_acceleration: vector![2., 4., 8.],
        ..Default::default()
    };
    // Check the transition through the cross-covariance between the current pose and a saved
    // pose. Process noise never enters this block, regardless of how we discretize it.
    state
        .covariance
        .fixed_view_mut::<15, 15>(0, 15)
        .fill_with_identity();
    let advance = |s: &mut State| s.predict(ms(10), &imu, vector![-1., 2., 0.3]).unwrap();
    let mut nominal = state.clone();
    advance(&mut nominal);
    for i in 0..15 {
        let epsilon = 1e-7;
        let mut perturbed = state.clone();
        let mut e = SVector::zeros();
        e[i] = epsilon;
        perturbed.inject(&e);
        advance(&mut perturbed);
        let error = perturbed.robot_to_local.inner * nominal.robot_to_local.inner.inverse();
        let dv = perturbed.velocity.inner - error.rotation * nominal.velocity.inner;
        let mut numerical = SVector::<f64, 15>::zeros();
        numerical
            .fixed_rows_mut::<3>(0)
            .copy_from(&error.rotation.scaled_axis());
        numerical.fixed_rows_mut::<3>(3).copy_from(&dv);
        numerical
            .fixed_rows_mut::<3>(6)
            .copy_from(&error.translation.vector);
        numerical
            .fixed_rows_mut::<3>(GYRO_BIAS)
            .copy_from(&(perturbed.gyroscope_bias.inner - nominal.gyroscope_bias.inner));
        numerical
            .fixed_rows_mut::<3>(ACCEL_BIAS)
            .copy_from(&(perturbed.accelerometer_bias.inner - nominal.accelerometer_bias.inner));
        let analytic = nominal.covariance.fixed_view::<15, 1>(0, 15 + i);
        assert!((numerical / epsilon - analytic).amax() < 1e-6, "column {i}");
    }
}

#[test]
fn observation_jacobians_match_left_group_perturbations() {
    fn check<const M: usize>(
        s: &State,
        model: impl Fn(&State) -> Option<(SMatrix<f64, M, DIM>, SVector<f64, M>)>,
    ) {
        let (analytic, _) = model(s).unwrap();
        for axis in 0..DIM {
            let residual = |epsilon| {
                let mut shifted = s.clone();
                let mut step = SVector::zeros();
                step[axis] = epsilon;
                shifted.inject(&step);
                model(&shifted).unwrap().1
            };
            let numeric = (residual(-1e-6) - residual(1e-6)) / 2e-6;
            assert!(
                (numeric - analytic.column(axis)).amax() < 2e-6,
                "observation column {axis}"
            );
        }
    }
    let previous = Isometry3::new(Vector3::new(1.2, -1.5, 0.9), Vector3::new(-0.2, 0.3, 1.3));
    let mut s = filter(previous);
    s.clone_pose_covariance(LEG);
    s.clone_pose_covariance(CAMERA);
    s.leg = Some((ms(0), s.robot_to_local));
    s.camera = Some((ms(0), CameraGeometry::default(), s.robot_to_local));
    let delta = Isometry3::new(
        Vector3::new(0.2, -0.04, 0.05),
        Vector3::new(0.05, 0.12, -0.2),
    );
    s.robot_to_local = (previous * delta).framed_transform();
    let frame = image();
    s.local_to_field = Some(linear_algebra::Isometry2::new(
        linear_algebra::Vector2::zeros(),
        0.1,
    ));
    check(&s, |s| s.leg_model(Vector2::new(0.2, -0.04)));
    check(&s, |s| {
        s.camera_model(delta * Isometry3::rotation(Vector3::new(0.04, -0.06, 0.1)))
    });
    check(&s, |s| {
        let (pose, map) = s.field_pose_map()?;
        let (j, residual) = Projection::new(&frame).mark_model(
            &pose,
            &frame.associations[0],
            &parameters().visual,
        )?;
        Some((j * map, residual))
    });
}

#[test]
fn projected_alignment_matches_robot_field_motion() {
    let mut s = filter(Isometry3::new(
        Vector3::new(2., -1., 0.5),
        Vector3::new(0.2, -0.3, 0.7),
    ));
    s.local_to_field = Some(linear_algebra::Isometry2::wrap(
        nalgebra::Isometry2::identity(),
    ));
    s.inject_alignment(Vector3::new(0.4, -1., 3.));
    let (pose, field_map) = s.field_pose_map().unwrap();
    let map = State::planar_correction_map(&pose, &field_map).unwrap();
    for axis in 0..DIM {
        let mut step = SVector::zeros();
        step[axis] = 1e-6;
        let mut full = s.clone();
        full.inject(&step);
        let mut planar = s.clone();
        planar.inject_alignment(map * step);
        let planar_pose = |state: &State| {
            let field = state.field_pose().unwrap().inner;
            Vector3::new(
                field.rotation.euler_angles().2,
                field.translation.x,
                field.translation.y,
            )
        };
        assert!(
            (planar_pose(&full) - planar_pose(&planar)).amax() < 1e-11,
            "axis {axis}"
        );
    }
}

#[test]
fn projected_mark_covariance_matches_dense_joseph_update() {
    let p = parameters();
    let mut s = filter(Isometry3::translation(0., 0., 1.));
    let frame = image();
    s = s
        .with_alignment(s.robot_to_local.inner.framed_transform(), &frame, &p.visual)
        .unwrap();
    s.clone_pose_covariance(LEG);
    let (pose, map) = s.field_pose_map().unwrap();
    let (j, _) = Projection::new(&frame)
        .mark_model(&pose, &frame.associations[0], &p.visual)
        .unwrap();
    let h = j * map;
    let planar = State::planar_correction_map(&pose, &map).unwrap();
    let noise = Matrix2::identity() * s.visual_feature_noise_variance;
    let cross = s.covariance * h.transpose();
    let innovation = h * cross + noise;
    let mut gain = SMatrix::<f64, DIM, 2>::zeros();
    gain.fixed_rows_mut::<3>(ALIGNMENT)
        .copy_from(&(planar * cross * innovation.try_inverse().unwrap()));
    let remaining = Covariance::identity() - gain * h;
    let expected =
        remaining * s.covariance * remaining.transpose() + gain * noise * gain.transpose();
    // With zero innovation the estimate stays fixed, so the tangent reset has no effect.
    s.correct_alignment(h, Vector2::zeros(), planar).unwrap();
    assert!((s.covariance - expected).amax() < 1e-12);
}

#[track_caller]
fn assert_valid_covariance(covariance: &Covariance) {
    let asymmetry = (covariance - covariance.transpose()).amax();
    assert!(asymmetry < 1e-9, "covariance asymmetry: {asymmetry}");
    let minimum = covariance.symmetric_eigen().eigenvalues.min();
    assert!(minimum >= -1e-9, "minimum covariance eigenvalue: {minimum}");
}

#[test]
fn clone_covariance_and_interleaved_stream_gaps() {
    let mut s = filter(Isometry3::translation(1., 2., 0.5));
    let camera = Some(CameraGeometry::default());
    s.predict(ms(5), &rest(), linear_algebra::Vector3::zeros())
        .unwrap();
    s.observe_visual_odometry(camera_sample(5, 0, 1, Isometry3::identity()), camera);
    s.predict(ms(10), &rest(), linear_algebra::Vector3::zeros())
        .unwrap();
    s.observe_kinematic_odometry(kinematic(10, 5));
    let map = State::local_pose_map();
    assert_eq!(s.covariance.fixed_rows::<6>(LEG), map * s.covariance);
    s.predict(ms(15), &rest(), linear_algebra::Vector3::zeros())
        .unwrap();
    let before = s.local_estimate();
    // Even consecutive timestamps cannot bridge an epoch change.
    s.observe_visual_odometry(
        camera_sample(15, 5, 2, Isometry3::translation(0.1, 0., 0.)),
        camera,
    );
    assert_eq!(before, s.local_estimate());
    assert_eq!(s.leg.map(|(time, _)| time), Some(ms(10)));
    s.predict(ms(20), &rest(), linear_algebra::Vector3::zeros())
        .unwrap();
    s.observe_kinematic_odometry(kinematic(20, 10));
    let before = s.local_estimate();
    s.observe_visual_odometry(
        camera_sample(20, 15, 2, Isometry3::translation(0.04, 0., 0.)),
        camera,
    );
    assert_ne!(before.pose, s.robot_to_local);
    assert_valid_covariance(&s.covariance);
    s.observe_visual_odometry(camera_sample(20, 15, 3, Isometry3::identity()), None);
    s.observe_visual_odometry(camera_sample(20, 15, 2, Isometry3::identity()), camera);
    assert!(s.camera.is_none());
}

#[test]
fn field_updates_are_gauge_independent_and_never_move_local() {
    let p = parameters();
    let field = Isometry3::translation(0.02, 0., 1.);
    let frame = image();
    let mut reference: Option<(Matrix4<f64>, Matrix6<f64>)> = None;
    for local in [
        Isometry3::translation(0., 0., 1.),
        Isometry3::new(Vector3::new(2., 3., 1.), Vector3::z() * 3.13),
    ] {
        let mut s = filter(local);
        let local_before = s.local_estimate();
        let mut startup = frame.clone();
        for mark in &mut startup.associations {
            mark.detection.inner.x -= 8.0;
        }
        s = s
            .with_alignment(field.framed_transform(), &startup, &p.visual)
            .unwrap();
        let mut updated = s.corrected_by_marks(&frame, &p.visual).unwrap();
        assert_eq!(local_before, updated.local_estimate());
        let estimate = updated.field_estimate().unwrap();
        assert!(estimate.pose.inner.translation.x.abs() < 0.02);
        if let Some((pose, covariance)) = reference {
            assert!((estimate.pose.inner.to_homogeneous() - pose).amax() < 1e-9);
            assert!((estimate.covariance - covariance).amax() < 1e-9);
        }
        reference = Some((estimate.pose.inner.to_homogeneous(), estimate.covariance));
        let mut bad = frame.clone();
        bad.associations.last_mut().unwrap().detection = point![1e6, 0.];
        assert!(updated.corrected_by_marks(&bad, &p.visual).is_none());
        updated = updated
            .with_alignment(field.framed_transform(), &frame, &p.visual)
            .unwrap();
        assert_eq!(local_before, updated.local_estimate());
    }
}

#[test]
fn field_correction_rejects_duplicate_marks() {
    let p = parameters();
    let field = Isometry3::translation(0., 0., 1.);
    let mut s = filter(field);
    let mut frame = image();
    s = s
        .with_alignment(field.framed_transform(), &frame, &p.visual)
        .unwrap();

    frame.associations.push(frame.associations[0]);
    assert!(
        s.with_alignment(field.framed_transform(), &frame, &p.visual)
            .is_none()
    );

    frame.source = VisualAssociationSource::Tracking;
    frame.associations.truncate(1);
    assert!(s.corrected_by_marks(&frame, &p.visual).is_some());

    frame.associations.push(frame.associations[0]);
    assert!(s.corrected_by_marks(&frame, &p.visual).is_none());
}

#[test]
fn rotations_cross_pi_without_discontinuity() {
    let mut s = filter(Isometry3::rotation(
        Vector3::z() * (std::f64::consts::PI - 0.001),
    ));
    let before = s.robot_to_local.inner.rotation;
    s.predict(
        ms(10),
        &ImuState {
            angular_velocity: vector![0., 0., 0.2],
            ..rest()
        },
        linear_algebra::Vector3::zeros(),
    )
    .unwrap();
    assert!(s.robot_to_local.inner.rotation.scaled_axis().z < 0.);
    assert!((s.robot_to_local.inner.rotation.angle_to(&before) - 0.002).abs() < 1e-9);
    assert!(s.local_estimate().covariance.cholesky().is_some());
}

#[test]
fn height_uses_ground_contact_only_on_supported_intervals() {
    let mut state = filter(Isometry3::translation(0., 0., 0.7));
    let feet = [Vector3::new(0., 0.05, -0.5), Vector3::new(0., -0.05, -0.4)];
    let before = state.robot_to_local;
    state.observe_feet(feet, false);
    assert_eq!(before, state.robot_to_local);
    state.observe_feet(feet, true);
    assert!((state.robot_to_local.inner.translation.z - 0.5).abs() < 0.001);
}

#[test]
fn relative_motion_observations_recover_injected_bias() {
    let mut s = filter(Isometry3::identity());
    s.model.visual_odometry_sigma = 0.002;
    let gyro = Vector3::new(0.015, -0.012, 0.018);
    let accel = Vector3::new(0.12, -0.08, 0.16);
    let mut truth = filter(Isometry3::identity());
    let camera = Some(CameraGeometry::default());
    let mut previous = Isometry3::identity();
    s.observe_visual_odometry(camera_sample(0, 0, 0, previous), camera);
    for i in 1..=1800 {
        let t = i as f64 * 0.01;
        let w = Vector3::new(0.4 * t.cos(), 0.6 * (0.7 * t).sin(), 0.3);
        let force = truth.robot_to_local.inner.rotation.inverse()
            * Vector3::new(t.cos(), (0.7 * t).sin(), 9.81);
        let sample = |w: Vector3<f64>, a: Vector3<f64>| ImuState {
            angular_velocity: linear_algebra::Vector3::wrap(w.cast()),
            linear_acceleration: linear_algebra::Vector3::wrap(a.cast()),
            ..Default::default()
        };
        truth
            .predict(
                ms(i * 10),
                &sample(w, force),
                linear_algebra::Vector3::zeros(),
            )
            .unwrap();
        s.predict(
            ms(i * 10),
            &sample(w + gyro, force + accel),
            linear_algebra::Vector3::zeros(),
        )
        .unwrap();
        if i % 5 == 0 {
            let pose = truth.robot_to_local.inner;
            s.observe_visual_odometry(
                camera_sample(i * 10, (i - 5) * 10, 0, previous.inverse() * pose),
                camera,
            );
            previous = pose;
        }
        if i % 300 == 0 {
            assert_valid_covariance(&s.covariance);
        }
    }
    assert!((s.gyroscope_bias.inner - gyro).norm() < 0.004);
    assert!(
        (s.accelerometer_bias.inner - accel).norm() < 0.025,
        "{:?}",
        s.accelerometer_bias
    );
}
