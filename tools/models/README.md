# Robot models

The `.blend` files are the editable sources for these visual models. Fetch them
with Git LFS (`git lfs pull` from the repository root). Each file contains one
robot, its materials and its joint drivers. Install [uv](https://docs.astral.sh/uv/)
to build from this checkout. The first run sets up Python 3.13 and downloads
Blender's `bpy` 5.3.0 package (about 408 MiB on Linux x86-64). Desktop
Blender is only needed for interactive editing and animation.

| Model | Root | Controls | Manufacturer description |
|---|---|---:|---|
| [Booster K1](robots/k1/k1.blend) | `K1` | 22 | `K1_22dof.urdf` |
| [Booster T1 Standard](robots/t1/t1.blend) | `T1` | 23 | `T1_23dof.urdf` |
| [Booster T2](robots/t2/t2.blend) | `T2` | 31 | `T2_31dof.urdf` |
| [Unitree G1 with rubber hands](robots/g1/g1.blend) | `G1` | 29 | `g1_29dof.urdf` |

## Build animation and interchange files

From `tools/models`, run one of:

```sh
uv run models build              # All four robots
uv run models build k1           # Just the K1
uv run models build t1 t2 g1     # A selection
```

The build saves an optimized copy, reopens it to validate the rig, then
exports the GLB from the saved pose. For example, `uv run models build k1` produces:

- `output/k1.blend` for posing and animation in Blender.
- `output/k1.glb` for importing the saved pose into other applications.

**Save animation work outside `output/`.** Rebuilding replaces the generated
files. Git ignores this directory.

## Editing and animation

For model improvements, edit `robots/<name>/<name>.blend` and rebuild.
For animation, open the generated `.blend`. It has the same joint controls
and materials. Rigid mesh modifiers such as bevels, Boolean cuts, subdivision
and normal transfers are baked once so Blender can skip them when a joint
moves. Cable hooks, joint drivers and linkage constraints remain live.

Select the root object and open **Object Properties → Custom Properties**.
Joint angles are in radians. Hover over a value and press `I` to keyframe it.
Keep the named links, their pivots and the driver targets intact. Blender uses
meters, Z up and +X forward. The saved pose determines the preview and export.

## Review and export

To run individual steps, use the commands below from `tools/models`.
Omit model names to process all four masters. For validation, rendering
and GLB export, add `--optimized` to use previously built copies.

```sh
uv run models validate
uv run models optimize k1
uv run models render k1
uv run models render --optimized k1
uv run models export k1 t1
```

Validation checks the object hierarchy, external libraries, packed images,
control counts, saved joint limits and driver response to a pose change.
It does not check collisions. Attach before/after PNGs from `output/` to
model changes for review. Each preview frames its robot independently.

Each GLB contains the visible robot in meters with Y up, named rigid nodes
and embedded PBR textures. Tileable maps approximate procedural surface grain.
The exporter evaluates modifiers and constraints at the saved pose. Animation
clips, joint limits and Blender drivers stay in Blender. When posing a GLB,
the consuming application must handle dependent parts such as ankle rods and
cables.

## Simulator model

The [simulator](../simulator/README.md) draws a light copy of the K1 with one
simplified mesh per link and plain materials. After changing the K1, rebuild it:

```sh
uv run models simulator k1
cp output/k1_simulator.glb ../simulator/assets/k1.glb
```

The simulator finds links, ankle cranks, rods and the torso shell by their
names in the `.blend` file. The torso shell wears the team's jersey color.

## Stadium crowd

[fans.py](src/robot_models/fans.py) models the simulator's spectators in four
poses. The simulator chooses the colors of their clothes. After a change, run:

```sh
uv run fans
cp output/fans.glb ../simulator/assets/fans.glb
```

## Sources and licenses

The models derive from manufacturer visual meshes and URDF joint definitions.
Changes include articulated Blender hierarchies, surface finishes, optics,
fasteners and housing details. Some dimensions and finishes were estimated
from photographs. Use the manufacturer's mechanical descriptions for physics.

- K1, T1, T2: [BoosterRobotics/booster_assets at 12a9751](https://github.com/BoosterRobotics/booster_assets/tree/12a97516f57469078707afb587a5f84c1cb110d1/robots)
  ([BSD 3-Clause](licenses/booster.txt)).
- G1: [unitreerobotics/unitree_ros at 37e8cf5](https://github.com/unitreerobotics/unitree_ros/tree/37e8cf528f1e2bded0cd615b63b7b66b6881b3cc/robots/g1_description)
  ([BSD 3-Clause](licenses/unitree.txt)).

Include the applicable manufacturer license and notices when redistributing
the models or exports.

## RoboCup models

The [generator setup](../machine-learning/synthetic-data/docs/SETUP.md)
includes the explicit Git LFS pull for [packed masters](robocup). From
`tools/models`, convert a single source with the same CPU exporter as the
generator. Each K1, T1 or T2 export also writes a JSON rig description.

```sh
uv run --locked python -m robot_models.nyx robocup/balls/classic.blend output/classic.glb
uv run --locked python -m robot_models.nyx robots/k1/k1.blend output/k1.glb
```

Use metres and Z up for static meshes. Pack all images and keep lighting,
including ambient occlusion, out of base colour. Use opaque Principled
materials and unmirrored UV islands. Set the object property `export_name`
to name the exported mesh and node. Set `bake_size` to the side length in
pixels to bake base colour, metallic, roughness and normal onto the first
UV layer. Bake normal strength into the pixels. Unsupported graphs stop
conversion. Nyx 0.2.1 ignores coat (T2 visor and K1 lens and casing), sheen
(K1 nylon) and specular level (K1 shin). The converter reports the affected
materials and retains the corresponding glTF extensions.

After installing the generator's render environment, run from
`tools/machine-learning/synthetic-data` on a supported GPU. Replace `classic`
with a manifest model ID or `k1`, `t1` or `t2`.

```sh
.venv/bin/python -m robocup_synth.blender.compare classic
```

Open `classic.png` to compare Cycles on the saved source with Nyx on its
staged GLB. Both use a neutral stepped sky, one camera, the Cycles silhouette
and Reinhard tone mapping. The view selects one near pose or shoe and hides
goal drapes. It excludes scene-specific wear, outfits and lighting.
