use std::ops::AddAssign;

use booster::ImuState;
use color_eyre::{Result, eyre::ensure};
use coordinate_systems::Robot;
use nalgebra::{Isometry3, Matrix3, Point2, SMatrix, UnitQuaternion, Vector3};
use ros_z::time::Time;

use super::{lie, state::*};

const NOISE: usize = 9; // Gyroscope, integration and acceleration, three axes each.
const UNCHANGED: usize = DIM - MOTION;

impl State {
    /// Advance to the requested source time using the previous IMU reading throughout.
    pub fn predict(
        &mut self,
        time: Time,
        imu: &ImuState,
        angular_acceleration: linear_algebra::Vector3<Robot, f64>,
    ) -> Result<()> {
        ensure!(
            time >= self.time && time.abs_diff(self.time) <= self.max_imu_gap,
            "unsupported IMU interval"
        );
        let dt = time.abs_diff(self.time).as_secs_f64();
        let pose = self.robot_to_local.inner;
        let rotation = pose.rotation.to_rotation_matrix().into_inner();
        let omega = imu.angular_velocity.inner.cast::<f64>() - self.gyroscope_bias.inner;
        let mut gravity = Vector3::zeros();
        let mut acceleration = Vector3::zeros();
        let mut lever_arm_jacobian = Matrix3::zeros();
        if let Some(cal) = &self.accelerometer {
            let arm = cal.position.inner;
            let force = (imu.linear_acceleration.inner.cast::<f64>() - cal.bias.inner)
                .component_mul(&cal.scale)
                - self.accelerometer_bias.inner
                - angular_acceleration.inner.cross(&arm)
                - omega.cross(&omega.cross(&arm));
            gravity.z = -self.model.gravity;
            acceleration = rotation * force + gravity;
            lever_arm_jacobian = rotation
                * ((omega.cross(&arm)).cross_matrix() + omega.cross_matrix() * arm.cross_matrix());
        }
        ensure!(
            omega
                .iter()
                .chain(acceleration.iter())
                .all(|v| v.is_finite()),
            "nonfinite IMU"
        );
        let velocity = self.velocity.inner;
        let position = pose.translation.vector + dt * velocity + 0.5 * dt * dt * acceleration;
        let velocity = velocity + dt * acceleration;
        let angle = omega * dt;
        let mut attitude = pose.rotation * UnitQuaternion::from_scaled_axis(angle);
        attitude.renormalize();
        self.robot_to_local.inner = Isometry3::from_parts(position.into(), attitude);
        self.velocity.inner = velocity;
        self.propagate_covariance(dt, rotation, angle, lever_arm_jacobian, gravity);
        self.propagate_alignment_covariance(dt);
        self.time = time;
        Ok(())
    }

    fn noise_jacobian(
        &self,
        dt: f64,
        rotation: Matrix3<f64>,
        angle: Vector3<f64>,
        lever_arm_jacobian: Matrix3<f64>,
    ) -> SMatrix<f64, MOTION, NOISE> {
        let pose = self.robot_to_local.inner;
        // The same bias error affects the entire interval between IMU samples.
        let gyro =
            pose.rotation.to_rotation_matrix().into_inner() * lie::rotation_right_jacobian(angle);
        let mut input = SMatrix::<f64, MOTION, NOISE>::zeros();
        input.fixed_view_mut::<3, 3>(ROTATION, 0).copy_from(&gyro);
        input
            .fixed_view_mut::<3, 3>(VELOCITY, 0)
            .copy_from(&(self.velocity.inner.cross_matrix() * gyro + lever_arm_jacobian));
        input.fixed_view_mut::<3, 3>(POSITION, 0).copy_from(
            &(pose.translation.vector.cross_matrix() * gyro + 0.5 * dt * lever_arm_jacobian),
        );
        input
            .fixed_view_mut::<3, 3>(POSITION, 3)
            .copy_from(&rotation);
        input
            .fixed_view_mut::<3, 3>(VELOCITY, 6)
            .copy_from(&rotation);
        input
            .fixed_view_mut::<3, 3>(POSITION, 6)
            .copy_from(&(0.5 * dt * rotation));
        input
    }

    fn propagate_covariance(
        &mut self,
        dt: f64,
        rotation: Matrix3<f64>,
        angle: Vector3<f64>,
        lever_arm_jacobian: Matrix3<f64>,
        gravity: Vector3<f64>,
    ) {
        let input = self.noise_jacobian(dt, rotation, angle, lever_arm_jacobian);
        // Only the first nine rows of F differ from the identity. Update those rows, including
        // their cross-covariances with biases, pose clones and alignment.
        let mut transition = SMatrix::<f64, MOTION, INERTIAL>::zeros();
        transition
            .fixed_view_mut::<MOTION, MOTION>(0, 0)
            .fill_with_identity();
        transition
            .fixed_view_mut::<3, 3>(VELOCITY, ROTATION)
            .copy_from(&(dt * gravity.cross_matrix()));
        transition
            .fixed_view_mut::<3, 3>(POSITION, ROTATION)
            .copy_from(&(0.5 * dt * dt * gravity.cross_matrix()));
        transition
            .fixed_view_mut::<3, 3>(POSITION, VELOCITY)
            .copy_from(&(Matrix3::identity() * dt));
        transition
            .fixed_view_mut::<MOTION, 3>(0, GYRO_BIAS)
            .copy_from(&(-dt * input.fixed_view::<MOTION, 3>(0, 0)));
        if self.accelerometer.is_some() {
            transition
                .fixed_view_mut::<MOTION, 3>(0, ACCEL_BIAS)
                .copy_from(&(-dt * input.fixed_view::<MOTION, 3>(0, 6)));
        }
        let cross = transition * self.covariance.fixed_rows::<INERTIAL>(0);
        let mut live = cross.fixed_columns::<INERTIAL>(0) * transition.transpose();
        for (i, variance) in [
            self.imu.gyroscope_noise_density.powi(2),
            self.imu.integration_noise_density.powi(2),
            self.accelerometer
                .as_ref()
                .map_or(self.accelerometer_process_noise_variance, |cal| {
                    cal.noise_density.powi(2)
                }),
        ]
        .into_iter()
        .enumerate()
        {
            let g = input.fixed_view::<MOTION, 3>(0, 3 * i);
            live += g * g.transpose() * (variance * dt);
        }
        for (offset, sigma) in [
            (GYRO_BIAS, self.gyroscope_random_walk),
            (ACCEL_BIAS, self.accelerometer_random_walk),
        ] {
            for axis in 0..3 {
                self.covariance[(offset + axis, offset + axis)] += dt * sigma * sigma;
            }
        }
        let unchanged = cross.fixed_columns::<UNCHANGED>(MOTION);
        self.covariance
            .fixed_view_mut::<MOTION, MOTION>(0, 0)
            .copy_from(&live.symmetric_part());
        self.covariance
            .fixed_view_mut::<MOTION, UNCHANGED>(0, MOTION)
            .copy_from(&unchanged);
        self.covariance
            .fixed_view_mut::<UNCHANGED, MOTION>(MOTION, 0)
            .copy_from(&unchanged.transpose());
    }

    fn propagate_alignment_covariance(&mut self, dt: f64) {
        if let Some(alignment) = self.local_to_field {
            // Landmarks correct drift in Local → Field so the Local trajectory stays continuous.
            // Apply yaw noise about the robot to avoid moving it around the field origin.
            let xy =
                alignment.inner * Point2::from(self.robot_to_local.inner.translation.vector.xy());
            let pivot = Vector3::new(1.0, xy.y, -xy.x);
            let model = &self.model;
            let mut diffusion = pivot * pivot.transpose() * model.alignment_yaw_random_walk.powi(2);
            for axis in [1, 2] {
                diffusion[(axis, axis)] += model.alignment_translation_random_walk.powi(2);
            }
            self.covariance
                .fixed_view_mut::<3, 3>(ALIGNMENT, ALIGNMENT)
                .add_assign(dt * diffusion);
        }
    }
}
