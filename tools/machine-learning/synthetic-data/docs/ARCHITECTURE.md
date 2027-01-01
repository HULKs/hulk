# From one scene to two training images

A frame is one instant on one pitch. Its name combines an allocation,
a division and a six-digit slot, for example `stadium--small_000000`.
The camera, observer, players, ball and light belong to that instant.
Both views keep its name and split. Each gets its own projection, depth,
part IDs, image effects and visibility decisions.

## Planning

1. `inputs` reads the YAML recipe, verifies every asset against its manifest
   and checks that the requested balls exist. Each allocation fixes a name,
   venue, seed, count per field and ball palette. The default recipe makes
   9,000 scenes and 18,000 images.
2. `scene.schedule` draws a `Frame` for every slot. The seed is the allocation
   seed plus 100,000 per division and the slot index. Procedural divisions
   split 80/10/10 into train, validation and test. Each split cycles
   through a shuffled palette. Up to four procedural frames or twelve
   captured frames share a `Condition`.
3. `scene.place` groups slots by layout. `scene.venue` fits goals to the
   field, reserves floor space and supplies the same scenery for placement
   and assembly. `scene.stadium` builds both procedural perimeters.
   `scene.hall` adds the building, furniture and neighbouring pitches.
4. `scene.rig` poses the cached robot links and cable segments.
   `scene.robots` places articulated players
   using K1 motion samples or opponent joint cycles. `scene.observer` and
   `scene.feet` choose a camera for both crops. `scene.people` fills
   seats, spectator areas and on-field roles from the dressed cast.
5. `population` stores each resulting `Scene` by content hash. A shoe
   example and its no-ball partner share actors, sensor draw and condition.
   `scene.audit` checks the delivered pairs, motion splits and rare poses.

The records use metres, radians, Z up and WXYZ quaternions. The origin is at
pitch centre, X along its length. `fields` holds nominal dimensions.
`scene.field` and the selected goal measurements determine the final paint,
landmarks, post diameter and depth. `CameraPose` fixes the raw optical frame,
motion sample and sensor seed. Each projection has a separate `Camera`.

## Model sources

The [manifest](../assets/manifest.tsv) binds each asset ID to its kind, file,
SHA-256, credit and measurements. Packed Blender files live under
[`tools/models/robocup`](../../../models/robocup). The four HDR skies, four
turf texture packs and cast landmarks live in `assets`. The articulated
robots use the existing masters in [robots](../../../models/robots).
Builders live on `feat/robocup-synth-static-models`.

During input resolution `blender.provision` runs the [shared converter](../../../models/README.md#robocup-models)
in separate CPU processes. A file lock serializes writers for each source and
a directory rename publishes the completed conversion and checksums together.
Robot conversion also records driver axes, constraints and cable hooks and
prepares local link files. Run identity covers source checksums, code and the
locks pinning Blender and the runtime. Local checksums detect damaged cache
entries without assuming that two machines produce identical GLB bytes.

Trimesh handles geometry. The `gltf` module carries the material records,
samplers, encoded maps and tangents through posing and batching. Dressing
edits the relevant fields for prints, cloth, wear, paint and wood stain.
Robot roughness varies by condition. Generated turf, tape, net cords and
light panels define their own materials. Nyx sets panel radiance per scene.

## Preparing and rendering a batch

`runner` groups the full plan by allocation, division, split and condition.
Procedural batches hold up to four pairs. Captured batches share a volume
and hold up to twelve. The first pair determines the range. If a redraw
moves a camera across volumes, the affected pairs still belong to their
original range and load separately from other volumes. A command
locks one byte per requested pair in `.planning` for the duration of the run.
The directory lock serializes plan creation and redraws. Release needs both
the directory lock and all ranges.

Each CPU planner prepares at most one batch ahead of the renderer. Workers
exchange batch descriptions over multiprocessing pipes and keep geometry
in scratch. A retry or partial resume assembles the full batch in the same
order to preserve instance IDs.

- `backend.prepare` calls `scene.assemble` for a batch. It joins the shared
  scenery, goal nets, clothed actors and turf. `staging` moves images to
  the run cache and shares them by content and colour space. All colour
  maps use sRGB DDS with linear-light mipmaps so the same texture works
  for both albedo and emission. Preparation stops above
  512 distinct textures to avoid corrupt images or a renderer crash.
- `prepared` writes transforms shaped [frame, instance, 4, 4], an activity
  mask [frame, instance] and one local triangle array [N, 3, 3] per raster.
  It writes `layout.json` last. The order of instances fixes their IDs even
  when a part is inactive. Workers map the arrays read-only
  until the end of the batch.
- `render.capture` loads the scene once per batch. Nyx renders RGB at 4×
  and 2× linear supersampling for 544×448 and 1280×1088 respectively.
  PyTorch imports the pose and colour buffers through CUDA or HIP.
  `render.raster` draws sharp depth and IDs at the output pixel centres
  on the same GPU. An unknown binding in the native log invalidates
  the batch and triggers a retry in a fresh process.
  Nyx uses unit exposure before Reinhard. `render.image`
  meters procedural images separately. Captures share one meter per pair.
- `labels.write` checks each `View` and annotates before quantizing depth.
  The first pixel centre is (0.5, 0.5). Depth is optical Z in metres.
  ID zero means empty. A `Part` identifies a raw surface and its owner,
  so a fitted bib contributes to its robot. Each view retains its own
  accepted and rejected objects, landmarks and coverage measurements.

## Captured venues

- `captures.fit` builds a [private field directory](CAPTURES.md).
  `captures.venue`, `ply` and `survey` load its verified measurements.
  `inputs` shares a survey across appearances. `scene.schedule` draws a
  single training division and `captures.review` checks both crops before
  placement accepts the final eye.
- `runner` partitions each condition by selected volume. `scene.assemble`
  adds surveyed surfaces to the sharp raster. `prepared.Layout.capture`
  selects the registered cloud for Nyx and both projections.
- `captures.depth` and `tiles` accumulate Gaussian visibility on the raster
  rays. `captures.light` combines `probes`, `shadows`, `materials` and `detail`
  before `sensor` develops RGB. `captures.marks` supplies measured geometry,
  paint evidence and recorded-object ignores to the shared label writer.

## Recovery and publication

`plan.json` binds ordered frames, scene hashes, backend and input fingerprint.
The fingerprint covers the recipe, assets, runtime sources, locks, motion
tables, wardrobe, calibration and runtime versions. Device assignments can
change.
`storage.publish` links a closed temporary file into the cache. Concurrent
writers must produce identical bytes.

Each command uses private batch directories under `.work`. The first
command clears abandoned scratch before checking free space. The last
command removes scratch on success. The parent publishes complete frames
by directory rename. Resume verifies the scene identity and checksums of
all eight files in both views. A rejected view can trigger a recapture or
a new physical draw. The plan journals replacements and keeps shoe siblings
together.

`labels.release` rechecks the final population and exports the saved decisions
in plan order. It writes training targets, coverage totals, credits and
checksums for both sizes. `labels.validate` checks the staged dataset before
publication and also runs independently on a [released dataset](DATASET.md).
