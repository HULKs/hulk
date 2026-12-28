# NUbots K1

Run `./simulator --vs nubots --players 3 --field small` to play against NUbots.
The [package](../../../../nix/simulator/nubots.nix) includes the match player,
walking fixture, configuration and models. Both trials use the same pinned
revision. No SDK binaries or team Docker images are required.

## Autonomous 3v3

The [test shell](../VALIDATION.md) supplies all three teams and their working
directories. Run from the HULK root.

```sh
nix develop .#external --command cargo test --locked --release -p simulator --lib \
    external::tests::soccer::autonomous_match -- --ignored --exact --nocapture
```

The build runs the [clock test](soccer/timing.cpp) at 1× and 4× pacing. It checks
2 ms samples, 20 ms periodic callbacks, a delayed callback rounded up to the
next sample, a wall-clock pause and completion on a separate worker pool.
At halftime the simulator restarts all six processes with the sides reversed.

The [match test](../../src/external/tests/soccer.rs) uses the automatic referee,
two 60-second halves, 15 seconds of Ready and a four-second halftime.
The referee may stop the clock. Each half must reach Playing and Finished.
Every player must use 50 Hz camera detections with world data disabled, play
on the expected side, submit more than ten referee returns and report a ball
sighting less than half a second old in each half. The score is unconstrained.
Referee events use the selected team names, B-Human and NUbots.

### What runs in a NUbots player

* The [build](soccer/CMakeLists.txt) selects the competition soccer modules,
  native NUClear and Director, field, robot and ball localization, and the
  SimK1 walk, kick and get-up policies. The [player](soccer/player.cpp)
  supplies a single operator button press at startup. The team decides what
  to do. Each policy uses its original CPU model with one inference thread.
* The [clock](soccer/clock.hpp) advances only on a simulator sample. The
  player replies when NUClear is idle. Two build-local copies redirect the
  GameController and RobotCommunication UDP calls through the simulator.
  The original parsers, packet formats and send decisions stay in use.
  Other build adaptations load configuration once at startup and mark
  header functions inline for static linking.
* The adapter feeds serial encoders and IMU measurements to the policies.
  It estimates odometry from the lower foot and head pose from the K1 joint
  geometry. Battery is fixed at 100%. The native get-up planner sees trunk tilt.
  The adapter unprojects ball, player, goalpost and field intersection detections
  with the team's lens utility. It emits camera metadata without pixels.
  Neither rendering nor detector inference runs in the control loop.
* The [field adapter](soccer/field.hpp) generates a private YAML overlay for
  each player from the selected geometry and the player's nominal walk-in slot.
  NUbots defends positive X, so the adapter rotates the slot by half a turn.
  The selected radius also sets the ball centre height for camera projection.
  See [Play on any field](../README.md#play-on-any-field) for a 5v5 example.
* For defensive kickoffs, the overlay swaps the field-relative targets of
  players 4 and 5 so they walk in from their own sidelines without crossing.
  All other formations keep the team's original targets.
* The simulator starts localization immediately (`start_time_delay: 0`).
  The default one-second delay resets odometry after the players have
  already started turning toward their kickoff positions.
* The overlay selects NUbots' greedy landmark matching (`use_hungarian: false`).
  NLopt repeats the assignment for every candidate pose, so a full recovery
  search with Hungarian matching can exceed the 15-second reply deadline.
  Greedy matching reduces the cost but can take more attempts to recover
  after a referee placement. Simulated time stays fixed during each search.

## Localization and recovery checks

Run the [goalkeeper test](../../src/external/tests/soccer.rs) in the same shell.

```sh
nix develop .#external --command cargo test --locked --release -p simulator --lib \
    external::tests::soccer::nubots_goalkeeper -- --ignored --exact --nocapture
```

The host compares the first 15 native referee returns with the corresponding
physical trunk positions during the eight-second walk-in. The 90th percentile
must be below 10 cm. A sign error in the camera mount pitch biased distant
landmarks. Correcting the rotation from the [K1 model](../../assets/k1_robot.xml)
reduced the measured error from 49.1 cm to 2.3 cm in a local comparison.
The separate projection test uses a surveyed pose and skips this transform.

Prefix the same command with one of these optional stress cases.

| Setting | Disturbance at 8 s |
| --- | --- |
| `K1_FALL=forward` | Add 3 m/s along the trunk's forward axis in the horizontal plane. |
| `K1_FALL=backward` | Add 1.9 m/s in the opposite direction. |
| `K1_FALL=side` | Restore the side pose from player 3 at 75 s in the original recording, at rest at the goalkeeper's location. |

The host must observe a fall and an upright trunk throughout seconds 17–18.
A penalty invalidates the run because referee placement can lift the robot.
The native get-up planner and policy retain all motion decisions. Logs identify
each player and milliseconds since its process started, including get-up
transitions and field localization warnings.

The forward and side cases can both fail. If the referee moves a player
upright, the subsequent `get-up completed` message does not establish an
unaided recovery.

In the side case the policy continues to send joint targets.
Several targets exceed the joint ranges. Clipping them or changing the
get-up action scale did not reliably resolve the pose. The adapter preserves
the original commands and model. A failed trial is visible as a test failure.

The native field localizer starts an uncertainty search after more than 100
consecutive rejected updates and a three-second cooldown. While the robot
is tilted the adapter suspends horizontal foot odometry, so it misses motion
during a tumble. Referee relocation also moves the body independently of
the feet. Both can leave a large position error even with calibrated rays.

On a penalty, NUbots resets its field estimate to the configured walk-in
pose. The adapter used to keep the pre-penalty odometry. It now follows the
[native sensor module](https://github.com/NUbots/NUbots_K1/blob/023d1c41f736d62667eda3f77c852c3655ddba25/module/input/Sensors/src/Sensors.cpp)
and zeros the planar position and yaw on the first sample after
`ResetFieldLocalisation`. It also starts a fresh support-foot measurement.
The player still has to localize from field observations.

In a 3–0 HSL Small rerun, all six uncertainty searches occurred while the
affected player was penalized. The referee placed players about 3.93 m
from the field's longitudinal axis. The [native reset search](https://github.com/NUbots/NUbots_K1/blob/023d1c41f736d62667eda3f77c852c3655ddba25/module/localisation/FieldLocalisationNLopt/src/localisation/reset.cpp)
seeds positions only 0.2 m beyond the sideline, or 3.2 m from that axis
with zero odometry. That gap can make sideline recovery difficult. The
simulator leaves the search bounds and referee placements intact and
does not send placement coordinates to the player.

## Walking trial

This trial connects [NUbots' K1 migration snapshot](https://github.com/NUbots/NUbots_K1/tree/023d1c41f736d62667eda3f77c852c3655ddba25)
to one external player using the same [Booster SDK subset](../README.md#booster-c-motion-client)
as B-Human. It runs their [SimK1Walk](https://github.com/NUbots/NUbots_K1/tree/023d1c41f736d62667eda3f77c852c3655ddba25/module/skill/SimK1Walk)
controller, which produces serial motor targets at 50 Hz. The robot role that
uses the vendor's high-level `Move` service is outside this test.

Run the standalone walking test from the HULK root.

```sh
nix develop .#external --command cargo test --locked --release -p simulator --lib \
    external::tests::motion::walk_and_stop -- --ignored --exact --nocapture
```

### Walking integration

A local [test executable](walk.cpp) replaces
NUClear's scheduler and message routing for this one skill. The simulator
receives only ordinary K1 commands. The client gets no world data.

* The [build](walk.cmake) selects the bodies of the upstream C++ reactions
  from the pinned source files into the build directory. It compiles the
  original observation construction, gait phase, inference, joint limits,
  gains and both directions of `HardwareIO`'s serial mapping. The upstream
  ONNX Runtime wrapper loads the original `walk.onnx` on CPU.
* The fixture supplies the fields used from `RawSensors` and `BoosterLowCmd`,
  loads the YAML with yaml-cpp, supplies a [clock and logger](nuclear), and
  calls the skill every tenth 2 ms sample. It requests Custom before the first
  sample, keeps the head neutral and feeds scripted velocity requests.
* The reusable SDK changes were factory-created readers and writers, their
  close operations, and motor mode accessors. No new wire fields or driver
  branches were needed. Individual motor power and firmware modes remain
  unmodeled. The adapter reports enabled motors and stores the command mode
  locally. Joint torques still come from the normal K1 control law.

This is a local integration of another team's code. The team has not tested
the setup independently. The pinned source ranges depend on how this version
embeds motion in NUClear lambdas. Recheck them when changing revisions.
The walking trial skips Director arbitration, get-up, kicks,
perception, firmware odometry, fall notifications and match traffic.

### Pass conditions and result

The [host test](../../src/external/tests/motion.rs) checks 4,000 advancing
samples. After initial Damping it requires Custom with active leg gains.
Each target must stay fixed between 50 Hz updates. The trunk must remain at
least 0.45 m high and within 25° of upright.

The client requests zero velocity for 2 s, 0.45 m/s forward for 4 s and zero
for 2 s. During the walk, both feet must each provide single-foot support,
forward travel must exceed 1 m and lateral travel must stay below 0.5 m.
During the final second there must be continuous foot support and less than
0.10 m of drift.

The pinned run passed with 400 policy updates. It travelled 1.367 m forward
and 0.113 m laterally during the walk, then drifted at most 0.031 m in the
last second. Minimum trunk height was 0.533 m and maximum tilt was 5.67°.
The trial checks locomotion and stopping. It does not establish accurate
velocity tracking or equivalence to a physical K1.
