# Captured venues

A Gaussian reconstruction supplies the room and goals. The generator adds
players, visitors, the observer and the ball. **All captured views belong
to training**, including alternate appearances and refits.

## Add a field

The example recipe uses the generated test field. No recorded venue is
included in the repository. To try the pipeline without a survey or GPU,
run the [CPU checks](SETUP.md#cpu-checks). The `test_captured_pair` test
uses synthetic colour, rasterizes both sizes and validates the release.

1. Get the calibrated directory separately from its owner or
   [fit a new survey](CAPTURE_FIT.md). Keep it outside Git and Git LFS.
   Verify recording and distribution rights. Review the required `CREDITS.md`
   for privacy. Fit writes it from `--credit` and release copies its text.
2. Set `PITCH` to the directory containing `manifest.tsv`. Set `RECIPE` to
   your copy of [capture-example.yaml](../recipes/capture-example.yaml).
   Use `field_id` and keys under `appearances` from `$PITCH/venue.yaml`.
   Give each appearance its own allocation and seed range.
   Allocation, part, line and landmark names reach the dataset.
3. In the [render environment](SETUP.md), pass one `--asset-dir` per field.
   Use the same recipe and directories for generation, resume and release.
   Keep the run directory private.

```sh
.venv/bin/python -m robocup_synth smoke --recipe "$RECIPE" \
    --asset-dir "$PITCH" --output generated/preview
```

Smoke renders one pair per selected appearance. Without a recipe it adds
all supplied appearances to the small-division stadium and hall examples.
Include procedural allocations explicitly for generation. Each capture
uses one `division` for team sizes and seed offset, with `per_field` pairs.
The survey sets dimensions and ball radius. For radii missing from the
[kick catalog](../poses/catalog.json), see [pose export](../pose-export/README.md).

Captures omit two-a-side drills, substitutes and procedural crowds.
Visitor defaults in `venue` are `people: 0.35`, `companion: 0.55` given a
first visitor, `socks: 0` and `dark_tops: 0`. Linked shoe examples still
need someone wearing shoes.

## Directory

- `manifest.tsv` indexes `venue.yaml` under the field ID and each dependency
  under `field_id/filename`. For a hand-built directory call
  `robocup_synth.captures.venue.write_manifest(root, credit)` and supply
  `CREDITS.md` separately. The loader verifies local paths and hashes.
- `venue.yaml` gives the field ID, metric `field`, `source_to_field`,
  `grid_spacing`, `halfway` ribbon ID, `appearances`, `response` and
  optional `ignore` spheres and `ignore_crossings` map. Field Z points up.
  Transform a source point
  as `translation + scale * R @ point` with a unit WXYZ quaternion.
- Each distinct background needs a binary little-endian Gaussian PLY with
  float32 XYZ, log scales, WXYZ rotation, opacity logit and degree 0–3
  spherical harmonics. Appearances can share files and vary lamp flux,
  cloth and shadow return, and sharpening.
- Each appearance lists `volumes` in order. At the final optical centre,
  select the first with `a*x + b*y + c*z + d < 0`. Equality falls through.
  End with a default without a plane. Both crops share this selection.
- `response.detail` accepts `baked`, `noise` or a tile with contrast and
  pitch in metres per texel. Store signed luminance residuals under
  `detail` in `detail.npz` in units of 1/32 standard deviation. Optional
  correction windows reference NPZ arrays of sRGB bytes under `rgb`.
  The array centre is the origin, with +Y toward decreasing rows.
  For low carpet contrast try `noise` or a tile instead of `baked`.

### survey.npz

Use numeric arrays and Unicode strings without pickle. Positions are in
field metres. [The generated pitch](../tests/splat_fixture.py) shows two
appearances and a volume boundary.

| Key | Meaning |
| --- | --- |
| heights | Floating Z grid indexed by Y then X, origin at each axis length divided by two and rounded down. Clamp outside samples. |
| anchor_ids, anchor_classes, anchor_xyz | Parallel names, classes and N×3 positions. Supply only observed anchors. |
| line.ID | N×2×3 paired XYZ edges in stroke order including paint lift. Split gaps. Run halfway toward +Y. Use penalty_{end}_{arm} for cross arms and center_0 for a kickoff stripe. |
| vertices.ID, faces.ID | N×3 vertices and M×3 zero-based triangle indices for each opaque part. Separate uprights, bars, rails and obstacles. Match upright IDs to GoalPost anchors. Omit net threads. |
| coverage | N×4 planes. All signed distances must be nonpositive. Zero rows leave the planner's bounds unchanged. |
| doubt.ID | N×3 points along one suspect paint centreline, including lift. List its ID in each affected volume's doubts. |
| lamps | XYZ, RGB, relative power and shadow flag per row. Multiply power by appearance flux. |
| panels, fixtures | Reflector rectangles (left, right, front, back, Z, RGB) and optional XY constraints on detected highlights. Use empty arrays of width 8 and 2 when absent. |

## Light and depth

Fit checks each volume with the renderer’s carpet meter. It samples
opaque turf within 45 mm of Z = 0. Median green sets the default gain.
Directional metering requires degree-three harmonics. Lamps, reflector
panels and probes light actors. A shared floor atlas casts shadows from
links, garments and the ball. Garment seams and grazing detail can shift.
Both views share gain, white balance and exposure. Only RGB receives blur,
sharpening and sensor noise.

The sharp raster uses surveyed surfaces for depth and IDs. At each sampled
ray, Gaussians more than 15 cm ahead of a target contribute foreground
opacity. For ground, paint and the parts of uprights within 20 cm of Z = 0,
those centres must also exceed Z = 20 cm. Survey low obstacles explicitly.
Foreground transmission scales lighting corrections. A hit behind at
least 95% opacity becomes environment. Ground, paint and uprights also
require 95% total opacity and valid expected optical depth. Only reliable
hidden hits can shorten depth. Dense, wide splats can be slow.

## Labels and doubtful paint

For a hand-built venue, map each L, T or X junction with a different arm
count to its measured class in `venue.yaml` under `ignore_crossings`.
The loader checks the map against the surveyed ribbons. Follow the
[fit guide](CAPTURE_FIT.md) to review any disagreement.

Each crop uses its final RGB and corrected IDs. A cropped shaft can support
a box without a base keypoint. The kickoff strip must extend visibly beyond
the halfway line. A strong match displaced by at least 25 mm can turn a
landmark into an ignore. For recorded objects, give a
[class](../robocup_synth/labels/training.py), XYZ centre and radius
including uncertainty in `ignore`. Each crop adds a 1.5 pixel margin and
covers at least one stride cell. Remove unwanted RGB upstream.

Trace each recurring paint defect within 25 mm of the measured centreline.
The planner retries a pose when either crop resolves three consecutive
25 mm stations at least three pixels wide. This precedes actor occlusion
and can discard good views. Distant unresolved lines keep their labels.
Unmarked doubles and motion streaks can survive. Repair widespread defects
before fitting.
