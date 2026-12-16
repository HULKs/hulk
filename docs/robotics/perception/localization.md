# Localization and coordinate frames

## From measurements to a field pose

`localization-3d` uses an ordered Lie EKF to combine field-mark associations, IMU data, visual odometry, and kinematic information. It publishes the timestamped pose estimate on `localization/estimate` and tracking status on `localization/status`.
[Ordered EKF](https://github.com/HULKs/hulk/blob/main/crates/nodes/localization-3d/examples/README.md) · [Vision](vision.md)

Consumers that need a 2D pose match the estimate's timestamp to a nearby `robot_to_ground` transform and project the result to `ground_to_field` as `Isometry2<Ground, Field>`.
[Pose projection](https://github.com/HULKs/hulk/blob/main/crates/types/src/localization.rs)

## Coordinate frames

| Frame | Meaning | Typical use |
| --- | --- | --- |
| `Ground` | Robot-relative plane with the origin between the soles, projected onto the ground. Positive x points forward. | Local ball, obstacles, walking, and kick direction. |
| `Field` | Field-centered frame with positive x pointing toward the opponent's goal. | Tactics, teammate poses, and shared targets. |
| `World` | Field-centered frame with side-independent orientation. | Geometry that stays fixed when the team-side convention changes. |
| `NormalizedField` | Field coordinates scaled by half the field length and width. | Configured positions such as kickoff poses. |

[Frame definitions](https://github.com/HULKs/hulk/blob/main/crates/coordinate_systems/src/lib.rs) · [World-to-field transform](https://github.com/HULKs/hulk/blob/main/crates/nodes/world_to_field_provider/src/lib.rs)

Multiplying a point in `Ground` by `ground_to_field` expresses it in `Field`.
The inverse expresses a `Field` target in the receiving robot's `Ground` frame.
Each robot uses its own localization estimate, so observations expressed in `Field` can still differ across teammates.  
[Kicking](../motion/kicking.md#behavior-inputs) · [Path planning](../motion/path_planning.md) · [Team communication](hsl_network.md)
