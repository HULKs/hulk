# Survey a captured pitch

**Before leaving the site** tape the goal-line centre separation and an
independent sideline separation. Measure one line width, box dimensions,
circle and spot diameters, spot strokes, gaps, post diameters, clear opening
heights, depth and supports. Record slopes, border, obstacles, lamps, safe
camera footprint and heights, which volumes cover them, and rights to use
the data. Start with [Gaussian PLYs](CAPTURES.md#directory) in one
coordinate system. Keep them with detail files, drafts and reports in a
private folder outside Git. Keep the same `field_id` for all refits.

Use the [CPU environment](SETUP.md#cpu-checks) in `synthetic-data`.

```sh
fit=robocup_synth.captures.fit
.venv/bin/python -m "$fit" /survey/main.ply /survey/draft.json --division small
```

Open the printed file URL. The offline page shows one sampled cloud.
**Save draft** downloads JSON. Move it to the draft path and run the same
command to resume. To inspect another volume, substitute its PLY. The
volume menu only assigns doubts. JSON and YAML drafts also work directly.

```text
 +Y      2 -------- 6 -------- 4
         |          |          |   7 above positive goal
         |          +----------|--> +X
         |          |          |
         1 -------- 5 -------- 3     +Z out of plan
```

1. Enter the tape baseline in metres. Zoom with the wheel until each
   stripe spans several pixels. Select a stripe intersection, click the
   centre in plan, then use **Next**. Signs give X then Y. For **above**,
   click over the positive goal then click high on the upright in Side.
   Side slices through the selected Y and changes Z only. Use **Undo** to
   correct a pick. Save and reopen to get field metres and measured size.
   For an independent width check, add `width_check` next to `baseline`
   in the step 4 JSON box. Enter the sideline centre separation in metres.
2. Check all dimensions. Length and width include paint. Set known control
   Z values in `elevations` to preserve slope. Pick post bases. Independently
   check the penalty box front corners, circle crossings and post tops at
   the crossbar axis. Only `picks` and `checks` use source XYZ. Never reuse
   check coordinates for hand measurements.
3. In Coverage click a convex footprint and set camera Z limits. Extra
   planes intersect this hull. In Blocker enter a name and height, then
   click its convex footprint. Split complex obstacles. Measure support
   rails as radius and ordered XYZ centres, or supply closed `meshes` as
   vertices and triangle indices. Name goal rails `supports_-1` or
   `supports_1`. Check flux, response and any low shadow lamp warnings.
4. In Doubt select a volume, name a doubled or damaged stretch and click
   along its measured centre for at least 75 mm. Use a fresh name per
   stretch and list it on each affected volume. Mark recorded distractors
   with [class-specific ignore spheres](CAPTURES.md#labels-and-doubtful-paint).

A complete flat example uses source axes already in field metres.

```json
{
  "field_id":"pitch", "baseline":8.95, "width_check":5.95,
  "field":{"length":9,"width":6,"line_width":0.05,"border":1,
    "goal_area_length":1,"goal_area_width":3,"penalty_area_length":2,
    "penalty_area_width":4,"penalty_distance":1.5,"center_diameter":1.5,
    "corner_radius":0,"mark_diameter":0.1,"mark_shape":"cross",
    "mark_stroke":0.04,"goal_width":1.8,"goal_height":1.2,
    "goal_depth":0.5,"post_diameter":0.1,"ball_radius":0.075},
  "picks":{"corner_-1_-1":[-4.475,-2.975,0],"corner_-1_1":[-4.475,2.975,0],
    "corner_1_-1":[4.475,-2.975,0],"corner_1_1":[4.475,2.975,0],
    "halfway_-1":[0,-2.975,0],"halfway_1":[0,2.975,0],"above":[4.5,0,1],
    "post_-1_-1":[-4.475,-0.95,0],"post_-1_1":[-4.475,0.95,0],
    "post_1_-1":[4.475,-0.95,0],"post_1_1":[4.475,0.95,0]},
  "checks":{"circle_-1":[0,-0.725,0],"circle_1":[0,0.725,0],
    "penalty_area_front_-1_-1":[-2.525,-1.975,0],
    "penalty_area_front_-1_1":[-2.525,1.975,0],
    "penalty_area_front_1_-1":[2.525,-1.975,0],
    "penalty_area_front_1_1":[2.525,1.975,0],
    "post_-1_-1_top":[-4.475,-0.95,1.25],"post_-1_1_top":[-4.475,0.95,1.25],
    "post_1_-1_top":[4.475,-0.95,1.25],"post_1_1_top":[4.475,0.95,1.25]},
  "elevations":{}, "coverage":[[-4,-3],[4,-3],[4,3],[-4,3]],
  "heights":[0.2,1.5],"planes":[],"omit":[],"gaps":{"sideline_1":[[0.2,0.3]]},
  "hand":{"center_0":[0.04,[[-0.05,0,0],[0.05,0,0]]]},
  "ribbons":{"penalty_1_0":[[[2.95,-0.02,0.001],[2.95,0.02,0.001]],
                             [[3.05,-0.02,0.001],[3.05,0.02,0.001]]]},
  "blockers":{},"rails":{},"meshes":{},"floor_boxes":{},"confirm":{},
  "lamps":[],"panels":[],"fixtures":[],"response":{"detail":"baked"},
  "doubts":{"north":[[1,2.975,0.001],[1.5,2.975,0.001]]},
  "ignore":[{"class_name":"Ball","center":[5,1,0.1],"radius":0.13}],
  "appearances":{"day":{"volumes":[{"file":"main.ply","doubts":["north"]}],"flux":20}}
}
```

Set `RIGHTS` to the attribution text. Fit into a fresh directory.

```sh
.venv/bin/python -m "$fit" /survey/main.ply /survey/draft.json /survey/venue \
  --credit "$RIGHTS"
```

Review `draft.fit.html` for support by volume, overlays and withheld errors.
Use [stroke IDs](../robocup_synth/scene/field.py). Resolve every unsupported
mark explicitly. Put absent IDs in `omit`, including lost anchors. Omitting
`center` or `penalty_1` removes its arms too. For a missing post omit its
top check and measure or omit the bar. For paint gaps give fractional
intervals along the stroke. Surviving parts take suffixes `_0`, `_1`, etc.

If a junction still exists but has a missing or extra arm, keep its anchor.
The fitter counts arms extending at least 15 cm from the junction in each
volume. Check the reported mismatch against the paint. Correct the survey
or add the suggested `ignore_crossings` map to the draft and fit again.
For example, `"ignore_crossings": {"halfway_1": "LSpot"}` retains the ideal
T and ignores both readings. All volumes must agree.

For hand work, zoom and use a temporary named Doubt to read ordered XYZ
in the editor. Transfer points to `hand` with full width and remove the
temporary doubt from both lists. Paint follows the floor at picked XY.
Posts use diameter and exact XYZ from base to top. For variable widths,
pick one point on each edge across the stroke at each station. Keep the
same edge first, add 1 mm to floor Z and store pairs under `ribbons`.
Keep edges within 20 mm of the painted floor and widths within 50% of
the measured stroke width.
Run sidelines toward +X, halfway toward +Y and box sides from goal to front.
Keep `center_line` continuous. The fitter expects a transverse kickoff
strip and penalty crosses even when the division defaults to discs.
If glare hides turf colour, bound verified floor points tightly with
`floor_boxes` by PLY filename, each a list of min/max XYZ pairs. If surface
evidence is weak, inspect that cloud before listing IDs under its filename
in `confirm`. For unsupported runs over 25 cm, copy the exact stroke or
rail span from the report, including both XYZ positions and the final `m`.
An ID alone cannot confirm a span. Correct moved geometry upstream.

Review hand-set marks in `fit.txt`. [Smoke test](CAPTURES.md#add-a-field)
both sizes across volume boundaries for occlusion and doubled tape.
