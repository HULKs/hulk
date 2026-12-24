# Local K1 simulator

Run HULK motion and behavior against MuJoCo, inspect each robot in Twix and play
matches with the HSL GameController. All players run on this computer.

## Run

Fetch the Git LFS assets, including the K1 meshes and the ONNX models under
`etc/neural_networks`. From the repository root, run

```sh
./simulator
```

Click a slot on the pitch to field that many players. The bar below sets the
referee, field, ball, [estimators](PROFILES.md) and recording options.
The built-in referee is selected by default. Choose **GameController** to use an
external HSL GameController. Press **Start match**. Players warm up on the sidelines through
Damping, Prepare and Initial. The automatic referee sends Ready while the match
clock is paused. With an external controller, players wait for its packets.
Press the round **Run** button to advance the match.

Select a robot in the scene or either line-up for the body controls and gamepad.
Use **+** below a line-up to add another player without resetting the match.
The power button opens **End session** to return to setup. The simulator saves the setup under
`$XDG_CONFIG_HOME/hulks/simulator.json` (by default `~/.config/hulks/simulator.json`).

### Connect Twix

The simulator prints a Twix command with a free loopback port. To use a stable
port, run these commands in separate terminals.

```sh
./simulator --port 7450 --start --robots 2 --opponents 1
./twix --connect tcp/127.0.0.1:7450
```

Click a robot or its label in the scene, or select it in either line-up. Twix
follows the selection, including when you connect after the match starts.
You can change the namespace in Twix without affecting the simulator's controls.
The next robot click switches Twix back, even if you click the same robot again.
To keep a Twix window independent of simulator clicks, pass a namespace at
startup (`./twix /hulks/2 --connect tcp/127.0.0.1:7450`).

In **Map**, choose **Field** to see the player's estimate in its team's frame.
Twix follows the player's clock and projects `localization/estimate` using
`robot_to_ground`. Pausing
keeps the current pose visible. If you connect or switch players while paused,
the pose appears once play resumes and both inputs arrive.

The ROS-Z router listens only on loopback with discovery disabled. Each player's
raw Booster traffic stays private. Twix uses its usual Zenoh configuration and
`--connect` replaces its connection endpoints. The external GameController uses
separate UDP sockets.

### Command line and installation

Run `./simulator --start` to play with the same defaults as a fresh setup.
The match starts with one HULK and no opponents on `incheon_small`, the field's
ball size, automatic refereeing under Middle Advanced rules, the
`motion-behavior` profile, full graphics, stadium on and recording off.

Both `--start` and `--headless` ignore the saved setup. Without either flag,
the setup screen restores your last choices and applies any explicit options.
See `./simulator --help` for all defaults and accepted values.

| Settings | Options |
| --- | --- |
| Teams and field | `--robots`, `--opponents`, `--location`, `--ball` |
| Match rules | `--referee`, `--division`, `--advanced true` or `--advanced false` |
| Robot stack | `--profile` with a [profile name](PROFILES.md) |
| Rendering and output | `--graphics`, `--stadium true` or `--stadium false`, `--record` or `--record false` |
| Input paths | `--repository-root`, `--parameter-root`, `--model-directory` |

Install with `./pepsi install simulator --locked`. The installed binary searches
the current directory and its parents for `hulk.toml`, then falls back to
`HULK_DEFAULT_ROOT`. The `./simulator` launcher uses its own checkout.
Pass `--repository-root /path/to/hulk` to override either choice.

The selected checkout supplies the simulator assets, robot XML, parameters and
motion models. To use different robot parameters or models, override
`etc/parameters` or `etc/neural_networks` under **Recording** or with the
corresponding flag. Relative overrides use the working directory. Clear either
field to use the current checkout's default again.

The first build needs network access to fetch dependencies. On macOS,
`mujoco-rs` downloads a static build of MuJoCo 4.2.0 for Apple Silicon or Intel.
On Linux it downloads the shared library if it cannot find an installation.
The launcher uses the user cache and direct Cargo builds default to
`target/mujoco`. Set `MUJOCO_DOWNLOAD_DIR` to an absolute directory to share
the cache.

Use the development shell's ONNX Runtime or let the build download one.
On Intel Macs the pinned `ort` version has no prebuilt download. Set
`ORT_LIB_PATH` to the library directory of a local ONNX Runtime installation.

On Linux x86-64, the downloaded MuJoCo 4.2.0 library requires AVX. Without AVX,
the simulator exits with an illegal instruction before it can process `--help`.

## Controls

| Control | Effect |
| --- | --- |
| Space | Pause or resume physics, robots and the automatic match clock |
| Shift+Space | Stop or resume play while physics continues |
| R / N | Toggle the referee sheet / request the next match step |
| F1 | Enter Damping |
| Stand | Tap for Prepare or hold for one second and release for Initial |
| Walk | Hold for one second and release to enter Playing from Initial |
| 1 / 2 / 3 / 4 | View from the stands, from above, from behind the selected player's goal, or following the selected player |
| Drag, Shift+drag, scroll | Orbit, move and zoom the camera |
| M / Esc | Capture or release the fly camera |
| W/A/S/D, Q/E, Shift | Fly, descend or ascend, and move faster |
| Reset | Return the selected player to its spawn slot and restart it through Damping, Prepare and Initial. It rejoins the current match state. If paused, press **Run** to finish the restart. |

Use shortcuts over the scene with the camera released. Drag a ball or use the
selected robot's translation and rotation handles. Dragging pauses the
simulation and restores the previous mode on release. With an external referee, Delete removes a selected
ball. Stop and restart the simulator to clear a latched emergency stop.

## Automatic referee

The upstream [GameController](https://github.com/RoboCup-HumanoidSoccerLeague/GameController)
owns rule decisions, timers, scores and game packets. The simulator feeds it
poses and ball contacts, applies placements and whistles, and waits for robots
to acknowledge penalties before moving them. Automatic matches use private UDP
ports. Team 24 plays team 5. HULKs initially defend negative x and the teams
switch ends at halftime. Each robot restarts through Damping, Prepare and
Initial to reset localization. If you skip halftime while paused, press **Run**
to finish the resets before the second kickoff.

The referee judges the first ball in the scene. Moving it manually starts a new
scenario and clears the preceding restart and touch history. A restart waits
for physical placement. Defenders get time to retreat from free kicks. A valid
kick that clearly moves the ball releases positioning restrictions. The sheet
can override calls or disable automatic judgments. The true match state and the
delayed packets seen by the robots can differ.

**External GameController** listens for HSL packets on UDP 3838 and sends
returns to port 3939. Use **Add ball** and **Whistle** to manage the scene.
An external controller keeps its own clock during a pause or speed change.

## Scene

The ranks, grass and cloth of the nets only affect the picture. The ranks fit
around every field size. Their roof disappears where it is seen from outside. In
physics, soft panels behind the goal line catch the ball, so shots stay in the goal.
Robots and camera rays pass through these panels. The wall with the signs stops
balls and robots. Both also work in headless runs. A ball that flies over the
wall is not stopped by the ranks.

Choose **Field** during setup or **View** during a match to change graphics.
**Full** renders at the window’s native resolution with 3D grass across the
whole pitch. The blades thin out and widen with distance. **Reduced** lowers
the scene resolution and uses flat grass, simpler shadows and half the crowd.

Turn off **Show stadium** at either quality to replace the stands and sky
with a solid color. The lighting, rounded pitch edge and collision boundary
stay in place. For full grass without the stadium, run
`./simulator --start --stadium false`. Add `--graphics reduced` for flat grass.
The interactive setup remembers both choices.

The robots are light copies of the K1 in [tools/models](../models/README.md#simulator-model)
([BSD 3-Clause](../models/licenses/booster.txt)). Collisions still use the
manufacturer's meshes in `tools/machine-learning/konerl`.
The [crowd](../models/README.md#stadium-crowd) comes from the same tools and
celebrates its team's goals.
The ball is an unchanged copy of the
[FIFA TRIONDA Ball World Cup 2026](https://sketchfab.com/3d-models/fifa-trionda-ball-world-cup-2026-4c577717c59f44a882c48c5d8b5e41f8)
by About PES ([CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)).

Bevy renders the scene directly in the simulator window. The [egui overlay](src/theme.rs)
provides the setup screen and match controls.
It uses the fonts Barlow and Barlow Condensed under the
[SIL Open Font License](assets/fonts/OFL.txt).

## Headless runs

Run a fixed duration with the same physics worker, automatic referee and robot
nodes, without opening a window or connecting a gamepad.

```sh
./simulator --headless --seconds 60 --robots 2 --opponents 2 --profile localization --record
```

Headless runs default to ten seconds of simulation time. The command prints
the session directory after finalizing recordings.

For programmatic control, configure an MCP client to launch [the local stdio
server](MCP.md) with `./simulator-mcp`. It starts matches paused and supports
exact physics steps, scene edits, live ROS-Z observations and temporary parameters.

## Parameters and recording

Layers load in order from the base parameters, [simulator defaults](parameters),
the selected location and temporary per-player overrides. Physics and all robots
share the field dimensions. Restart to change the field or profile. Inspect
`ground_truth/` topics alongside the production outputs described in
[Profiles](PROFILES.md). Camera detections are synthetic.

Sessions go to `logs/simulator/` or `SIMULATOR_RECORDING_ROOT`. Each player has
a parameter snapshot, identity and `finished.json` with errors and drop counts.
Enable **Record MCAP** or pass `--record` to write a single `recording.mcap`
per player. Session metadata is saved even when recording is off.
If adding a player fails, a retry keeps the same robot namespace and writes
to a new directory such as `hulks/2-attempt-2` to preserve the first recording.

[Recording parameters](parameters/simulator_recording.json5) control topic filters
and queue capacity. A full queue drops samples without blocking the robot.
The recorder retains the local schema registries while draining queued samples.
External publishers must remain reachable for initial schema discovery. MCAP
log time follows the simulation clock and publish time preserves the source
timestamp. Topic replay does not restore the physics world.

## Verify

```sh
cargo test --locked -p simulator --lib
cargo test --locked -p twix --bin twix
```

With the motion models available and the GameController ports free, run the
following tests individually. They exercise all eight estimator combinations,
3D localization, physical penalty handling, halftime and dynamic team additions.

```sh
cargo test --locked -p simulator --lib startup_pause_resume -- --ignored
cargo test --locked -p simulator --lib localization_acquisition -- --ignored
cargo test --locked -p simulator --lib automatic_referee_robot -- --ignored
cargo test --locked -p simulator --lib five_players_dynamic -- --ignored
```

For the external controller round trip on Linux, run
`tools/simulator/tests/hsl/roundtrip.sh /path/to/GameController` with a checkout
of the revision pinned in [Cargo.toml](Cargo.toml). The test uses a private
network namespace and requires user namespaces, iproute2, Python 3 and the
controller's build dependencies.
