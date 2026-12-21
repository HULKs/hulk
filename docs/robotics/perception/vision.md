# Vision

## Image acquisition and detection

`image_receiver` publishes NV12 images on `inputs/left_image` and `inputs/right_image`. Each publication carries the source camera's capture time. At startup, the receiver publishes `inputs/camera_info` and `inputs/stereo_camera_info` once with the same timestamp. Late subscribers must request transient-local durability to receive calibration.
The detector subscribes to `inputs/left_image` and announces its capture source time before inference, then publishes the object vector on `detected_objects` with that source time.
The configured ONNX model supplies detections of balls, robots, goalposts, and field marks.
`camera_matrix_calculator` combines `inputs/camera_info` with the calibrated head mount. It publishes `head_to_left_camera_pixel` as a transient-local `CameraMatrix<Head, LeftCameraPixel>`.

The initial matrix uses the calibration source time. After a mount parameter update, the matrix takes effect at the later of the calibration source time and the parameter commit time.

Compose the calibration with measured poses at image time, for example `head_to_left_camera_pixel * head_to_robot.inverse() * robot_to_ground.inverse()`. The ball and obstacle filters select the kinematics sample nearest the exposure and the ground transform nearest that sample using ROS-Z source timestamps. They require a valid ground transform within 20 ms of the kinematics sample. A missing ground estimate leaves head and robot projections available.

[Image receiver](https://github.com/HULKs/hulk/blob/main/crates/nodes/image_receiver/src/lib.rs) · [Detector](https://github.com/HULKs/hulk/blob/main/crates/nodes/detection/src/lib.rs) · [Detection parameters](https://github.com/HULKs/hulk/blob/main/etc/parameters/base/detection.json5) · [Camera matrix calculator](https://github.com/HULKs/hulk/blob/main/crates/nodes/camera_matrix_calculator/src/lib.rs)

## Consumers

| Consumer | Use of vision data |
| --- | --- |
| `ball_filter` | Projects ball candidates into `Ground` and updates local ball hypotheses. See [ball tracking](filters.md#local-ball). |
| `obstacle_filter` | Projects detections and tracks obstacles. It can also use teammate poses. See [obstacle tracking](filters.md#obstacles). |
| `field_mark_association` | Associates field marks with the field model for [localization](localization.md). |
| `stereo_visual_odometry` | Matches left and right images by frame identifier and timestamps motion estimates with the left capture time. |

[Field-mark association](https://github.com/HULKs/hulk/blob/main/crates/nodes/field_mark_association/src/node.rs) · [Stereo visual odometry](https://github.com/HULKs/hulk/blob/main/crates/nodes/stereo_visual_odometry/src/lib.rs)

## Inspection

In Twix, select `inputs/left_image` and enable the object detection overlay to inspect bounding boxes, class labels, and confidence values.
[Twix image overlays](../../tooling/twix.md#image-overlays)

The former NAOv6 segmentation, line detection, and foot detection pipeline is described in the [historical vision page](https://github.com/HULKs/hulk/blob/37f26bf0f9d9eb87294cd874db395cc21a52c19d/docs/robotics/perception/vision.md).
