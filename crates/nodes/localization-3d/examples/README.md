# Ordered EKF

The robot runs the ordered Lie EKF in `localization3d`. It publishes
`localization/estimate` and `localization/status`; `robot_to_field` becomes available
after two consistent global field-mark observations. During a visual outage,
the last confirmed alignment still maps local motion into the field and
`LocalizationEstimate::degraded()` reports that vision no longer confirms the pose.
`debug/ekf_diagnostics`
reports update duration, counts, and IMU bias. Compare the estimate timestamp with
the receipt time for end-to-end latency. `localization3d.timing.announcement_lag`
is the restart-only ordering margin, currently 40 ms.

For a self-contained tracking experiment, run `cargo run -p localization-3d --example ordered_ekf`.
It runs the 30-state InEKF against synthetic IMU and field-mark messages on an
isolated ROS-Z logical clock. A visual result arrives 25 ms after exposure; the example
checks that the future queue holds newer IMU samples, then checks the corrected pose
and covariance. It starts with a field-pose seed; it does not exercise global recovery,
relative odometry, or hardware timing.

When upgrading an existing deployment, remove retired keys from parameter overlays.
Set diagnostic cadence with `localization3d.diagnostic_interval` and IMU settings
under `localization3d.imu`.
