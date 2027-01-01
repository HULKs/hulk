# RoboCup synthetic data

Generate labelled robot soccer scenes in a stadium, a convention hall or a
captured venue.
Each instant produces two rectified views from the same K1 camera at
544×448 and 1280×1088. Both belong to the same training, validation or test
split. Each view has its own visibility decisions for the field, ball, goals
and robots.

For a detector trained on the large view, first undistort the native
1280×1088 image with the camera's own K and D and the [wide projection
P](docs/DATASET.md#large-camera-input). On the K1 measured here, the
vendor's CameraInfo does not describe the large image. The 544×448
driver output is already rectified.

## First pair

Follow [setup](docs/SETUP.md) for the Linux driver and library requirements.
For CPU-only use, follow the [CPU checks](docs/SETUP.md#cpu-checks) after
downloading the inputs. These use Torch from the render group with the
development tools installed. Skip the render-only sync and smoke command below.
Rendering needs an NVIDIA or AMD GPU with hardware ray tracing. Start at the
repository root. New and existing clones need the explicit Git LFS pull
below to get the generator assets and poses.
The first sync installs Blender for model conversion. The first run converts
165 packed models on up to four CPU cores. Allow about four minutes and
460 MiB for the shared model cache.
For AMD, replace `--group render` with `--group rocm` in the second sync.
Repeat that sync after running the [CPU checks](docs/SETUP.md#cpu-checks).

```sh
nix develop .#synth  # Skip this line if you installed the tools without Nix.
git lfs install --local
project=tools/machine-learning/synthetic-data
git lfs pull --exclude="" --include="tools/machine-learning/synthetic-data/**,tools/models/robocup/**,tools/models/robots/k1/**,tools/models/robots/t1/**,tools/models/robots/t2/**"
cd "$project"
uv sync --managed-python --locked --project ../../models
uv sync --managed-python --locked --no-dev --group render
.venv/bin/python -m robocup_synth smoke --device 0 --output generated/smoke
```

By default, smoke renders one small-field scene per venue. Look under
`generated/smoke/frames/<name>/544x448/` and `1280x1088/` for `rgb.png`,
`depth.png`, `segments.png` and `record.json`. Release derives labels and ignores
from these files.

## Captured venues

[Captured venues](docs/CAPTURES.md) are handed over separately, outside
Git and Git LFS. Without them the default commands render the stadium and
hall. If the example recipe reports `Missing capture asset: 'test'`, supply
the field directory with `--asset-dir` and use its field ID and appearances
in your recipe. The [CPU checks](docs/SETUP.md#cpu-checks) exercise a
generated pitch without private inputs.

## Generate and resume

The [paired recipe](recipes/paired.yaml) schedules 9,000 scenes across
three field sizes. Use an empty directory on one filesystem for the run.
For one GPU, run the first command. To split the work, run the two commands
below it instead, each in a separate terminal.

```sh
.venv/bin/python -m robocup_synth generate --output generated/paired

.venv/bin/python -m robocup_synth generate --device 0 --range 0:4500 --output generated/paired
.venv/bin/python -m robocup_synth generate --device 1 --range 4500: --output generated/paired
```

`--device` is the PyTorch index after `CUDA_VISIBLE_DEVICES` or
`HIP_VISIBLE_DEVICES` takes effect. It defaults to 0. Each command runs one
renderer and prepares batches on the CPU with `--planners 2` by default.
With enough memory, try two commands on the same GPU with different ranges.
Each checks for 5 GiB free in the output filesystem at startup. Captured
venues need extra GPU memory for each renderer's cloud. Start with one
command per GPU and keep a venue together to reuse its loaded cloud.

`--range START:STOP` counts pairs from zero in plan order and excludes
STOP. Omit STOP to continue to the end or omit the option to render all
pairs. The first command creates the plan. Others wait for it. A batch
belongs to the range containing its first pair, even when other pairs
fall outside it. Overlapping ranges cannot run at the same time.

After Ctrl-C or a crash, resume with the same or different ranges. Keep
`plan.json`, `cache/` and `frames/` together. Each command verifies both
views of its completed pairs and renders missing ones. Changed inputs,
code, runtime or damaged checkpoints stop the run. Restore damaged files
from backup or move the affected frame directory outside the run to
regenerate both views.

GPU rendering can vary slightly between runs. Depth, masks and geometric
labels should repeat. RGB values and measurements or decisions based on
image contrast can differ.

The plan and rejection journal are synced to disk at each change. After a
power cut, resume checks image checksums. Missing frames are rebuilt and
damaged frames need the recovery steps above.

A lost worker or transient renderer failure gets at most two retries in a
fresh process. Finished pairs survive a worker crash. An unusable view
first gets a recapture, then up to two physical redraws, always with both
sizes and any shoe sibling. Three new scenes rejected without a completed
pair stop the run. Retries do not count.
Each venue also has a 1% rejection budget with a minimum of two slots.
A failed native load, upload, buffer request or lost device can recover
in a fresh process. Explicit memory exhaustion, disk errors, bad assets and
Python failures stop the run with diagnostics.

To change the allocation or ball palette, pass `--recipe path/to/recipe.yaml`.
Each extra `--asset-dir` needs a manifest and credits. Use the same input
arguments and render environment for release. See [optional footballs](docs/BALLS.md).

## Publish and check

```sh
.venv/bin/python -m robocup_synth release --source generated/paired --output generated/dataset
.venv/bin/python -m robocup_synth validate generated/dataset
```

Release requires a complete run with no active renderers.
Use smoke for visual inspection.
Choose a new release directory. Add `--hardlink` to share image files with
the source on the same filesystem. Edits to shared files affect both trees.
Only read-only captures can be linked. Release and validation use up to
four CPU processes by default. Set `--workers` for the available CPU slots.
Each release joins all recipe allocations and both views in plan order.

See [dataset contents](docs/DATASET.md), [architecture](docs/ARCHITECTURE.md),
[asset credits and sources](CREDITS.md) and [pose export](pose-export/README.md).
