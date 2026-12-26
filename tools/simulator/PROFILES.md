# Simulator profiles

Choose the estimator groups under **Profile** in setup or pass one name to
`--profile`. For example, `./simulator --start --profile localization` runs all three groups.
The [profile tables](src/profiles.rs) define what each group launches. Restart the
session to change the selection.

| `--profile` | Ball and obstacles | Body and odometry | Field position |
| --- | :---: | :---: | :---: |
| `motion-behavior` (default) | — | — | — |
| `filtering` | ✓ | — | — |
| `body-state-odometry` | ✓ | ✓ | — |
| `localization` | ✓ | ✓ | ✓ |
| `body-only` | — | ✓ | — |
| `position-only` | — | — | ✓ |
| `filtering-and-position` | ✓ | — | ✓ |
| `body-and-position` | — | ✓ | ✓ |

The simulator calls production node entry points in process and replaces hardware and perception inputs.
It does not start the full `hulk_ros_z` executable, real cameras, neural detection, stereo VO or audio capture.

| Profile | Additional real nodes | Remaining simulated observations |
| --- | --- | --- |
| Motion & behavior | Common stack below | Raw joint/IMU samples; perfect ground/camera geometry, field pose, selected ball and obstacles |
| Ball and obstacle filtering | `ball_filter`, `visual_kick_ball_selector`, `obstacle_filter` | Raw sensors; synthetic detections; perfect ground/camera geometry, planar odometry and field pose |
| Body state & odometry | `kinematics_provider`, `support_foot_estimator`, `ground_provider`, `camera_matrix_calculator`, `odometry` | Raw sensors, camera calibration, synthetic detections and perfect field pose |
| Localization | `localization_3d` (includes field-mark association) | Raw sensors, camera calibration, synthetic detections and camera-motion measurements substituting for stereo VO |

The first four profiles build on each other. Enabling an estimator group removes the corresponding truth substitutes from its production topics. Disabled groups keep those substitutes.
`search_suggestor` runs in every profile as part of behavior. Its hypothetical-ball subscriber is idle when `ball_filter` is disabled; no synthetic search policy or hypotheses are supplied.
All physical reference topics remain declared under `ground_truth/` in every profile, regardless of which estimators are running. Calibration is retained for late subscribers. Other references publish when a native subscriber is present, including raw MCAP recording. Production substitute inputs keep their original cadence independently of diagnostic demand.

## Common stack

Each player runs 23 nodes. Interactive sessions share a single `controller_handler` and routes its input to the selected player.

| Responsibility | Nodes |
| --- | --- |
| Behavior | `behavior_node`, `search_suggestor`, `ball_state_composer`, `rule_obstacle_composer` |
| Motion and protection | `motion`, `motion_inference`, `hardware_interface`, `fall_detection`, `safe_pose_checker` |
| Raw Booster inputs and body buttons | `low_state_bridge`, `button_event_bridge`, `button_event_handler` |
| Whistle | `whistle_filter` |
| LED output | `led_handler`, through the existing `hardware_interface` light RPC |
| HSL communications and state | `message_handler`, `message_filter`, `game_controller_filter`, `game_controller_state_filter`, `primary_state_filter`, `player_states_receiver`, `team_ball_filter` |
| Shared configuration and field side | `global_parameter_provider`, `world_to_field_provider` |

## Production topics

| Output | Motion & behavior | Ball and obstacle filtering | Body state & odometry | Localization |
| --- | --- | --- | --- | --- |
| Raw `rt/low_state`, `rt/joint_states` | Simulator | Simulator | Simulator | Simulator |
| `inputs/low_state`, `inputs/imu_state`, `inputs/serial_motor_states`, `inputs/parallel_motor_states` | Low-state bridge | Low-state bridge | Low-state bridge | Low-state bridge |
| Raw `rt/button_event` | Simulator button controls | Same | Same | Same |
| `inputs/controller_input` | Shared controller handler | Same | Same | Same |
| `detected_whistle` / `filtered_whistle` | Simulator / whistle filter | Same | Same | Same |
| `robot_kinematics`, `support_foot_state` | Truth | Truth | Real estimators | Real estimators |
| `robot_to_ground`, `ground_to_robot` | Truth | Truth | Ground provider | Ground provider |
| `head_to_left_camera_pixel` | Truth | Truth | Camera-matrix calculator | Camera-matrix calculator |
| `inputs/camera_info` | Simulator calibration | Simulator calibration | Simulator calibration | Simulator calibration |
| `inputs/odometry`, `odometry/kinematic_delta` | Truth | Truth | Odometry node | Odometry node |
| `current_odometry_to_last_odometry` | Not needed | No producer, matching production | No producer, matching production | No producer, matching production |
| `detected_objects` and its announcements | Not needed | Synthetic observations | Synthetic observations | Synthetic observations, including field marks |
| `ball_filter/ball_position`, `visual_kick/ball_position` | Truth | Real filters/selector | Real filters/selector | Real filters/selector |
| `obstacles` | Truth | Obstacle filter | Obstacle filter | Obstacle filter |
| Ball hypotheses | No producer | Ball filter | Ball filter | Ball filter |
| Search suggestions | Search suggestor | Search suggestor | Search suggestor | Search suggestor |
| `visual_odometry/current_left_camera_to_visual_odometer` | Not needed | Not needed | Not needed | Simulated camera motion |
| Field associations | Not needed | Not needed | Not needed | 3D EKF |
| `localization/estimate` | Truth | Truth | Truth | 3D EKF |
| `position_of_interest` | Minimal tool fallback using the selected ball topic | Same, using filtered ball | Same | Same |

The attention substitute follows the selected ball topic. With no available ball it looks one metre forward.
The `ground_truth/` namespace includes all scene balls with stable identities as well as the first-ball reference.
The simulator derives contact, geometry, camera motion and other references directly from physics.
No production estimator subscribes to these comparison streams.

## Sensor and estimator contracts

- The low-state bridge receives paired Booster and joint-state samples. Startup uses the real buttons,
  safe-pose checks and motion commands on a private clock. Joining a paused match leaves its clock unchanged.
- The simulator projects detections through the physical optical camera, including occlusion and image bounds.
  Goalposts use their bottom centre and field marks use their box centre. The association node receives
  image-space objects without true landmark identifiers. With localization enabled, the robot sees up to
  eight field landmarks per frame, retaining posts and the widest markings. The reference stays complete.
- The simulated odometer accumulates camera motion relative to the start of the current epoch.
  The optional delta in the same message relates consecutive camera poses, including head and body movement.
  A reset or robot edit starts a new epoch with identity motion and no cross-epoch delta.
- The production EKF publishes `localization/estimate`. A populated `robot_to_field` confirms
  field acquisition. During dead reckoning the EKF can retain this pose in the `LostTrack` state.
  Consumers match `robot_to_ground` to the 3D pose using the IMU source time in ROS-Z.
  The simulator keeps the planar reference on `ground_truth/ground_to_field`.
- [Simulator parameters](parameters) calibrate forward odometry for the K1 model and limit tracking
  matches to a 20-pixel radius for synthetic detections. Real robot defaults remain in the base layer.

## Known limitations

The localizer can choose a field orientation rotated by 180 degrees at startup on the opposite touchline.
At halftime the automatic referee restarts each robot on its new side before kickoff.
To test match logic with ideal poses, disable the localization group. The obstacle filter subscribes to a delta odometry
topic without a producer and falls back to identity for that step.

See [verification](README.md#verify) for startup, walking and pose accuracy checks
and [automatic referee](README.md#automatic-referee) for halftime.
