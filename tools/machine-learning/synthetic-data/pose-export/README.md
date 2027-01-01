# K1 poses

Fetch Git LFS, then use `robocup_synth.poses.read_catalog()`. The row index
within the catalog digest identifies a pose. Filter by the returned split,
family and, for kicks, ball radius. The scheduler sets pose shares.
Placement reuses the saved motions and checks contacts against the visual meshes.
The stored split and counts describe the simulation. The reader groups entire
episodes sharing a joint vector rounded to 0.01 rad, including reflections,
and uses the earliest episode’s split for each connected group.

## Rebuild on CPU

This optional step overwrites `poses/catalog.npz` and `poses/catalog.json`.
Follow [setup](../docs/SETUP.md) first. Outside Nix, install a C/C++ toolchain,
pkg-config and libclang for bindgen (Ubuntu: `build-essential pkg-config
libclang-dev`, Fedora: `gcc-c++ pkgconf-pkg-config clang-libs`). The first
build downloads Rust dependencies, MuJoCo and ONNX Runtime. The simulator
also needs the K1 policies and collision meshes from Git LFS.

From the repository root, with Rust 1.100.0 and uv available, run this
Bash block. The models lock selects Blender 5.3.0. To add a ball, append
its radius in metres to `extra`. Keep the list in order to preserve row IDs.

```bash
(
set -eu
extra=(0.105)
s=tools/machine-learning/synthetic-data
git lfs pull --include="etc/neural_networks/K1*.onnx,tools/machine-learning/konerl/model/meshes/**,tools/models/robots/k1/**"
work=$(mktemp -d)
uv run --managed-python --locked --project tools/models python "$s/pose-export/rig.py" "$work/rig.npz"
CARGO_PROFILE_DEV_OPT_LEVEL=0 cargo run --locked -p pose-export -- "$work/rig.json" 42 "${extra[@]}" > "$work/episodes.jsonl"
(cd "$s" && uv run --managed-python --locked python -m robocup_synth.poses.build "$work/rig.npz" "$work/episodes.jsonl")
rm "$work"/{rig.json,rig.npz,episodes.jsonl}
rmdir "$work"
)
```

The three division radii (0.075, 0.095 and 0.110 m) supply episodes
0–119. Static poses occupy 120–239. Each extra radius adds 40 kick-only
episodes after these, using the same policy and four floor frictions.
Each split must retain a strike, a fast foot (≥1.5 m/s) and a fast ball
(≥1 m/s) within 0.35 m of an ankle for every radius. A failed check
stops the build before writing the catalog.

The catalog records the seed, versions, joint order and SHA-256. Changes
to floating-point kernels, policies or solver versions can alter contacts.
The simulator uses 2 ms steps and 50 Hz policy updates. Each initialization
and all of its branches share one split. No two retained joint vectors
are within 0.005 rad on every joint. The visual check allows 2 mm of
surface compliance. Lying and random poses are grounded kinematically
and have zero velocities. Lying poses rest on an edge of the lengthwise
profile. Their stability under gravity is unknown.

The trunk transform removes horizontal translation and yaw. Linear
velocities, ball centres and ball velocities use this same placement frame.
Trunk angular velocity is body-local. Joint rates follow the serial joint
order. Support bits 1 and 2 indicate left and right foot contacts above 1 N.
Ankle distance uses the closer ankle and foot speed uses that foot's centre.

## Measured inputs

The three other files in `poses/` contain HULKs measurements. Angles
are radians and lengths are metres. They contain no images.

- `observer.npz` holds 2,000 standing and 2,000 walking K1 samples from
  October 2026. Each row gives the 20 non-head serial joints, torso roll,
  pitch and base height, walking flag, five-second block and split index
  (train, val, test). Keep the split when mirroring. Blocks with near-equal
  states in either orientation belong together.
- `camera.npz` gives 20,000 ground-relative head-camera samples from four
  October 2026 games. Columns are height, downward pitch, roll, pitch and
  yaw rates over 40 ms, head yaw and torso tilt. This is a sampling
  distribution shared by both resolutions.
- `x5.json` holds OpenCV stereo calibration for the K1 X5 camera with its
  raw intrinsics and both picture modes. The small mode is the rectified
  view its driver publishes. Measurements on a K1 confirmed that the
  large image retains the native lens distortion and optical axis.
  Its output projection is a design choice. We mapped the 1280×1088
  border through the native left K and D and chose a square-pixel
  focal length of 491.77 px just above the 490.19 px coverage limit.
  The principal point (624.70, 531.34) keeps the view inside the usable
  sensor area, excluding two blank rows and columns. No stereo turn
  applies to this view. See [large camera input](../docs/DATASET.md#large-camera-input).
