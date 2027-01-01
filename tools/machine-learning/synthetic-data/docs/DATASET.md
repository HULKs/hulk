# Paired RoboCup training data

Keep both directories, `544x448` and `1280x1088`, with symlinks intact.
Each is a standalone training tree. Relative paths below start in one tree.
Join the two streams by `id`. Never split by image or resize one set of
labels to fit the other. The crops and the evidence for visibility differ.

## Integrity and identity

- `release.json` records schema version, frame count, counts by venue/split,
  ordered classes, target schema, run fingerprint and digest of the recipe and
  manifests. Ball coverage counts per size include labelled balls, achieved
  cases and missed requests. A ball can satisfy multiple cases.
- `SHA256SUMS` covers every regular file except itself. Run
  `sha256sum --quiet -c SHA256SUMS` in each tree. The paired validator
  also checks relative links, splits, projections and sampled geometry.
- `README.md` is this guide. `assets.json` maps library IDs to kind, credit
  key and SHA-256. It and `CREDITS.md` cover the run’s asset library,
  including shipped assets that never appear in a frame. Extra folders
  contribute notices for selected assets. Keep `CREDITS.md`, `COPYING` and
  `booster.txt` with exports.
- `manifest.jsonl` contains one JSON object per physical frame in plan order.
  Schema 2 uses `id` (allocation, division and slot), `split` (train, val or
  test), `split_unit` (condition), `scene_seed`, `family` (play mode), `field`
  (division), `venue`, `venue_layout`, `condition_id` and `conditions` (venue,
  seed, severity, turf palette, sky, paint, fade and ball wear).
- `camera_pose` holds the raw left-eye position, camera-to-field rotation,
  sensor seed and motion index. `supersample` is the linear RGB factor.
  `exposure` records the sensor draw, including reference focal length
  `focal_544` and `ball_blur` and `foot_blur` lengths in output pixels.
  When a ball is present, `ball_angle` gives its motion in radians from
  image right toward image down, before camera motion.
  Meter readings, exposure gain, white balance, duration in milliseconds,
  image processing settings (isp) and optics describe the sensor response.

Both views share the head turn and its effective duration. For turns above
7 px at a 216 px focal length (about 16 px in the large view), the sensor
draws another duration from the same distribution until the sweep fits.
This leaves the shutter duration for moving balls and feet unchanged.

## Differences from schema 1

Paired views share `exposure.white_balance`, `exposure.exposure`, shutter duration
(`exposure.exposure_ms`) and sensor seed. Captured pairs share `exposure.meter.gain`.
Procedural views meter independently. Blur in pixels can differ within a pair.
For provenance when regenerating lines, use `fingerprint` in `release.json`
instead of a per-frame `generator_commit`. Branch on `schema_version` when
reading both formats. The YOLO trees use the same training layout.

## Large camera input

The synthetic 1280×1088 view covers about 105° horizontally and 96°
vertically. On a K1 we measured, the vendor's large image still has lens
distortion even with rectification enabled. Its CameraInfo reports a
different projection and no distortion. Do not use it to interpret those
pixels.

Before running a detector trained on this view, undistort the native
left image with that camera's own calibrated K and rational distortion
coefficients D. Use identity rotation and the following output matrix P
in OpenCV pixel-centre coordinates. Keep the output at 1280×1088.

```python
P = np.array([[491.77, 0, 624.70], [0, 491.77, 531.34], [0, 0, 1]])
maps = cv2.initUndistortRectifyMap(K, D, np.eye(3), P, (1280, 1088), cv2.CV_32FC1)
large = cv2.remap(native_left, *maps, cv2.INTER_LINEAR)
```

Check coverage for each lens. The synthetic images already use P.
The large view simulates blur and noise on the native sensor grid before
undistortion. Only colour is resampled. Depth and labels stay in P.
The 544×448 mode keeps the driver's stereo rectification and needs no
extra step. For older datasets read the projection stored in each view.

## Geometry and pixels

Field coordinates are metres from pitch centre, X along the length, Y across
the width, Z up. Angles are radians and quaternions are WXYZ. The rectified
`camera` gives width, height, near and far Z, position, pinhole K, empty
distortion and the 4×4 field_from_camera transform. Camera axes point right,
down and forward. Multiply homogeneous field XYZ by the inverse transform,
multiply camera XYZ by K and divide by Z. Pixel centres start at (0, 0)
in K and line vertices. **Add 0.5** for detection and ignore coordinates.
Boxes are xyxy pixel edges with exclusive upper bounds unless normalized.

- `image` selects `images/<split>/<id>.png`, 8-bit RGB at mid-exposure
  with sensor effects. `image_sha256` binds it to the capture. Sharp geometry
  stays at the central instant.
- `depth` selects `ground_truth/<split>/<id>.depth.png`. Read unchanged
  uint16. `depth_encoding` specifies optical Z in millimetres. Zero means
  empty, beyond 65.535 m or at the far clip. Use Z times the ray with Z=1.
- `segments` selects the adjacent `<id>.segments.png`, uint16 part IDs.
  `segment_table` maps decimal IDs to [class, owner, link]. Zero is empty.
  `segment_classes` gives semantic order. Links and clothing share owners.
- `field_model` stores realized dimensions, line width, paint height,
  marks (ID and XY centre), mark shape and diameter, and lines. Each line
  has ID, kind, and either start/end XY or centre (`center`), radius and
  start/end angles. These axes and all landmark positions (corners,
  crossings and spots) belong to the ideal field model. Visible stretches
  follow the drawn edges. Tape lines include `ribbons`, one list of paired
  XYZ edge samples per strip, including raised ends. Neighbouring ignores
  use the same translated surfaces. Procedural warp is null.
- Captured fields identify nominal values by key in `field_model.nominal_fields`.
  Measured centres and shapes describe the actual marks. Penalty marks
  are crosses (`mark_shape`) clipped to 24 cm for support. Kickoff uses
  only the transverse strip. Raw survey edges stay private.
  Measured junctions have a stricter occlusion rule. Adaptive recovery
  cannot override a hidden arm, even if a visible fragment has contrast.
- `objects.robots` gives ID, type, team, role, jersey colour/design/number,
  pose family, pose ID, joints in radians, motion episode, torso base XY,
  position and rotation. K1 IDs index the motion catalog. Opponent IDs index a
  model and family cycle. Observer IDs index measured rows with an
  optional `-mirror` suffix.
  `base.ground_z` gives the surveyed height at the robot ground point.
  `link_poses` maps links to field [x,y,z,qw,qx,qy,qz]. The separate
  observer retains its model, pose, joints, jersey and 4×4 link transforms.
  Own-body pixels occlude objects and never count as a labelled robot.
- `objects.ball` is null or has position, radius, quaternion_wxyz, asset_id,
  velocity in m/s and blur_px. Goal posts give ID, base, diameter and height.
  People and border objects carry ID, asset ID, position and yaw. People
  also have roles. Neighbouring pitch owners start with `neighbour_N/`.
- `field_features` lists ideal landmarks (ID, class, field position),
  labelled IDs, unlabelled reasons/status and decisions. Supervision is
  positive, ignore or none. Visibility is visible, occluded or outside.
  Truncated posts may retain a box with a masked base. Fragments are ignored.
  `boxes` holds accepted per-task annotations with ID, class, task, bbox,
  keypoints, visible bounds/pixel count and, where applicable, projected
  bounds, world anchors, robot surface proxies or ball truncation.
- `ball_coverage` separates planned case from labelled outcome, achieved
  cases and miss reason. Optional evidence includes crop, width in pixels
  and at 544, blur, estimated visible fraction, nearest ankle link, robot,
  distance in metres, foot target acceptance, foot pixels, separation and
  occlusion fraction. A shoe pair records source ID and seed, person,
  footwear, foot XYZ, ball presence, shoe pixels and pixel separation.
  Keep both members, all appearances of a condition and whole motion
  episodes together in one split.

## Targets

`targets/data.json` maps zero-based model, team, colour, object and semantic
IDs to names. Manifest `targets` gives three paths under `targets/<kind>/<split>`.

- `semantic/<split>/<id>.png` stores uint8 class IDs in order background,
  invalid_lens, turf, line_paint, floor, goal_post, goal_net, ball, robot,
  person, border_object, own_body. Mask semantic_ignore_id (invalid_lens).
- `instance/<split>/<id>.png` stores uint16 image-local IDs. Zero covers
  background, invalid lens, floor, turf and paint. Match by owner across views.
- `objects/<split>/<id>.json` repeats id, split, image and mask paths.
  `instances` joins instance_id to class, owner id and pixels. `team_kits`
  groups observed designs, outfield and goalkeeper colours and numbers.
  `objects` joins id, class, class_id and instance_id (zero if absent) to
  supervision, optional visibility, reason, bbox and ignore_source.
  Metric anchors (ball_center, robot_ground, post_base, field_mark) give
  field_xyz_m, camera_xyz_m, Euclidean range_m and horizontal ground_range_m.
  Robots add model, team and color with numeric IDs, role, goalkeeper,
  jersey_number and torso_pixels. Null means unknown. A visible torso
  need not have a legible number. Use positives for attribute losses.

## YOLO views and ignore handling

Each of `yolo`, `yolo/robot_pose`, `yolo/goal_pose`, `yolo/field_lines` and
`yolo/field_lines_padded` contains
`data.yaml` (names, point shape/order, split and sidecar paths), relative
`images`, three split lists and `{labels,ignore}/<split>/<id>.txt`.
Empty files are valid. Rows are class ID, normalized box centre XY and
width/height, then normalized XY and visibility per keypoint.

The single-point classes are 0 Ball, 1 GoalPost, 2 LSpot, 3 PenaltySpot,
4 Robot, 5 TSpot, 6 XSpot and 7 CenterSpot. Use the visible robot box,
ball centre, post base or mark. Each foot centre lies midway between its heel
and toe. For every pose, project the midpoint of both centres vertically
onto the ground to get the robot point.
Visibility 2 means in view, 0 masks a point (including hidden bases).
Ball and robot anchors have no occlusion test. Ignore rows use 1 or a
masked point.

The separate `yolo/robot_pose` view uses class 0 Robot. Its 18 points
follow the order in `data.yaml` and the manifest’s `keypoints`,
`world_keypoints` and `surface_proxies`. The first 14 match the DHRP order.

1. face
2. neck
3. right_shoulder
4. right_elbow
5. right_hand
6. left_shoulder
7. left_elbow
8. left_hand
9. right_hip
10. right_knee
11. right_ankle
12. left_hip
13. left_knee
14. left_ankle
15. right_heel
16. right_toe
17. left_heel
18. left_toe

In pose rows, 0 means outside the view (zero XY), 1 means in frame but
hidden or unresolved, and 2 means visible. Ankles mark the joint pivots.
Heel and toe lie just inside the shoe on its centre line, parallel to
the sole. Heel to toe points forward. Visibility for these three points
uses nearby visible shoe surface reconstructed from segment IDs and depth.
The pose box includes all in-frame points. Robot pose ignores contain
only the class and box. Only the first 14 points count toward deciding
whether a robot receives a label.

The separate `yolo/goal_pose` view uses class 0 Goal. The manifest’s
`goals` lists each frame box and its supervision. For complete goals,
`keypoints` and `world_keypoints` follow this order as seen from the pitch
looking at that goal, even when the camera is behind it.

1. left_base
2. left_top
3. right_top
4. right_base

The bases match the GoalPost axes at ground level. Each top is the
intersection of the post and crossbar axes. Surveyed frames follow the
measured tilt and crossbar slope. Horizontal flips use `[3, 2, 1, 0]`.
The clipped box encloses the two posts and crossbar with their thickness,
excluding the net and rear supports. The same 0/1/2 flags apply. A visible
corner needs nearby frame surface in depth and segments. Net strands
do not count as solid cover.

A positive needs at least two in-frame corners, one visible corner and
a recognized GoalPost. Tiny, blurred or heavily cropped frames become
class-and-box ignores, as do incomplete frames, neighbouring goals and
recorded background posts. Goal poses leave the single-point GoalPost
labels unchanged.

**Read the ignore sidecars.** Apply the same spatial augmentations as for
labels. Preserve matched positives. Suppress background loss for unmatched
predictions of the indicated class in the ignored region. Rejected actors
use residual pixels including clothing, then projected anchors, or no box.
A robot with just one joint in frame and less than 0.1% of the image
visible as that robot becomes an ignore. This includes hidden joints in
the count of in-frame joints. Complete poses have no such area threshold.
An `incomplete_marking` has two class-specific ignores at the same box,
one for the ideal junction and one for the measured shape with object ID
`<anchor>/<class>`.
Field ignores include neighbouring features. Point ignores include stride
padding. A trainer that skips the sidecars penalizes valid detections.
A `motion_blur` ignore means the sweep spans several thicknesses of the
visible silhouette and the developed image has weak local contrast. The
longer of ball and camera motion sets the direction for a ball. A readable
streak may stay positive. All boxes still describe mid-exposure geometry.

Both line views use class 0 FieldLine with five ordered samples at quarters
of projected arc length. A single vertex repeats. Ignore boxes cover
neighbouring paint with all points masked. Padded boxes have minimum sides
4 px if supported length reaches 12 px and half the stroke. Scale both
pixel thresholds by width/544. Shared `polylines/<split>/<id>.json` repeats
identity, image, size, camera, line width and coordinate system, and gives
ignore polygons (pixel edges) and visible stretches. Each stretch lists
source geometry, line ID/type, stretch ID, endpoint reasons and uncertainty,
length_px, supported_length_px and points. Points give uv, field_xyz_m,
line_parameter (0–1), width_px, visibility, optical_depth_m, camera_distance_m,
resolvable (at least 3 px), paint_supported, ideal_paint_fraction (4×4 grid)
and luma_contrast against turf. Missing measurements are null. Support
requires contrast ≥8 and a paint ID or ideal fraction ≥0.125.

## Pair review and training

Inspect both sizes at native resolution. Reject a pair for an incorrect
positive, an unmasked omission or a rendering defect that compromises the
training evidence. Keep a readable object marked only as ignore. It supplies
no positive target and the class-specific ignore protects it from background
loss. Record uncertain cases separately for one consistent final pass.

Keep a post's box loss when its base is hidden or outside the image. Mask
only its keypoint loss. In a 480-pair mixed-venue check, 81 of 616 post boxes
at 544 and 81 of 508 at 1280 had masked bases. Check that the trainer reads
all eight classes including CenterSpot. Use evaluation filters only for
evaluation.

Labels describe sharp geometry at mid-exposure. Motion can smear or double
a thin stroke. Projected marking boxes can be only a few pixels high.
Check fast balls and feet, support under rising robots and near-camera
obstructions in both images before accepting a new population.
