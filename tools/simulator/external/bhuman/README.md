# B-Human K1 motion and soccer tests

These tests run B-Human 2026 at revision
`2e3374ba896da8288607f9a1881b876642fe18b8`. The [fixture](motion.cpp)
loads the upstream K1 Motion graph. Its real `BoosterProvider` receives the
simulated hardware callbacks and publishes all 22 serial commands through the
[Booster adapter](../booster/include/booster/simulator.hpp). The simulator
has no B-Human code or models linked into it.

## Simulated K1 parameters

Both the motion fixture and the soccer worker pass `SimulatedK1` to B-Human's
`Settings`. Its [robot configuration](https://github.com/bhuman/BHumanCodeRelease/tree/2e3374ba896da8288607f9a1881b876642fe18b8/Config/Robots/SimulatedK1)
takes precedence over the default K1 files. The [soccer overlay](configuration.hpp)
supplies field geometry, the ball, setup poses, camera geometry and the
[simulated world model](config). With full regular
stiffness, the standing test measured Kp 50 for pitch, Kp 65 for roll and
Kd 2 for both axes at each ankle. The provider can change gains with the
stiffness request. Keep this selection in B-Human so other controllers
retain their own gains.

## Reproduce the tests

The [test shell](../VALIDATION.md) provides the packaged fixtures, B-Human
configuration and models. Run from the HULK root on Linux x86-64-v3.

```sh
nix develop .#external --command cargo test --locked --release -p simulator --lib -- \
  external::tests::unaided_stand external::tests::motion::native_motion \
  external::tests::soccer::detections external::tests::soccer::perfect_world \
  external::tests::soccer::both_team_projections --ignored --test-threads=1
```

The cross-team check compiles the pinned NUbots `utility::vision::unproject`
template with a rectilinear lens and B-Human's `Transformation::imageToRobot`.
It reads one simulator frame with a surveyed camera pose. It does not start NUClear.

## Autonomous soccer

Run three B-Human players against an empty goal for 90 simulated seconds.
Omit `--seconds 90` to watch in the window. Add `--world` to use the perfect
world model. The simulator prepares the team automatically.

```sh
./simulator --home bhuman --field small --robots 3 --opponents 0 --seconds 90
```

The [worker](soccer.cpp) runs the upstream Motion graph at 500 Hz and
Cognition at 50 Hz on the simulation clock. It supplies one activation in
place of the operator button. Native strategy and skills choose where to
walk, look and kick. The [transport adapter](transport.cpp) routes the native
GameController and team codecs over the match connection. Whistles arrive
as events. At startup the [field adapter](configuration.hpp) converts the simulator's
line centres, goal dimensions, ball radius and walk-in slots to millimetres.
It preserves the symbolic line and corner definitions shared by the upstream
field templates and the other K1 ball parameters. See [Play on any field](../README.md#play-on-any-field)
for a 5v5 example and custom locations.

* With world permission the worker requests 50 Hz team-relative state for
  `SimulatedWorldModelProvider`. The pose starts midway between the feet,
  as in B-Human's native simulator. This isolates behavior and motion.
* By default it requests only [camera detections](../PROTOCOL.md#synthetic-camera-detections)
  at 50 Hz alongside body and match inputs. The [percept adapter](perception.cpp)
  uses B-Human's camera matrix, joint readings and measurement covariance.
  The worker loads the [simulator camera](../../assets/k1_robot.xml) offset
  and pitch through B-Human's native configuration provider. The default K1
  offset would put the optical centre 35 mm too far left.
  It fits circles to visible arcs and associates intersections with lines.
  Native field feature processing, self-localization, ball filtering, obstacle
  modeling and opponent tracking stay enabled. No rendered image or visual
  detector is needed. The known walk-in positions initialize localization.

The [acceptance tests](../../src/external/tests/soccer.rs) shorten Ready to 15 s.
Both modes must score within 90 s. After the first return, each player must
report at least 15 poses and a ball sighting younger than 250 ms. Against the
physical midpoint of the feet, the 90th percentile position error must stay
below 0.10 m with world data or 0.50 m with detections.

To check kick alignment, the host compares at least ten fresh ball estimates
within 1.2 m against the previous cognition frame (20 ms earlier), matching
B-Human's referee returns. Median error must stay below 20 mm with detections.
With world data every error must stay below 1 mm. The [3v3 test](../nubots/README.md#autonomous-3v3)
checks contested play against NUbots across both halves.

## Standing

The [fixture](motion.cpp) replaces cognition with play-dead, prepare and stand
requests at 0, 40 and 140 ms, a neutral head and watchdog timestamps. The
robot starts on the floor with a free base and receives no ground truth.

After 3 s of settling, the [host](../../src/external/tests.rs) requires 60 s
of unaided standing (30,001 consecutive samples at 2 ms), then a clean Stop
and process exit. No reset or retry is allowed.

* The motion graph must report stand, upright and no emergency. Provider
  timestamps must match simulation time. Damping changes to Custom in one tick.
* The host checks foot contact, positive leg gains, trunk height ≥ 0.45 m,
  tilt ≤ 20° and horizontal drift ≤ 0.20 m. These measurements stay private.

## Walking and recovery

The [motion test](../../src/external/tests/motion.rs) runs for 25 simulated
seconds at 1×, resets while paused and repeats at 4×. The clock continues
across reset. Each client starts in Damping, enters Custom on the next sample
and must stay out of emergency and damping from 40 ms onward.

* Walk at 30% from 3 to 7 s. Pause at 5 s for 50 ms of wall time with the
  clock and sample count frozen. Require over 0.5 m of travel on either side
  of the pause, both single-foot supports and a return to stand.
* At 9 and 17 s, add +3.5 and −2.5 m/s to the free base's world Y velocity.
  Require a full second below 0.18 m trunk height, first face down and then
  face up. The motion graph must report a fall, fallen posture and `getUp`.
* Recover unaided within six seconds of each push and sustain the standing
  contact, gain, height and tilt checks for two seconds. All 22 measured joint
  angles must match within 0.001 rad across the two runs at every tick.

## Adaptations and limitations

[Build integration](adapter.cmake) selects the provider's robot branches in a
generated copy, reads sensor timestamps from B-Human's simulated clock, drives
its 10 ms mode polling thread with simulation time and wakes it at shutdown.
Reads of the physical CPU and GPU temperature files return no data. Motion
modules, joint mapping, calibration, neural policies and gains remain upstream.

The [Booster client](../README.md#booster-c-motion-client) connects with a
2 ms command lifetime before graph construction. Each Custom reply requires
a fresh serial packet. Destroy the graph before calling `stopped()`.

The model has serial ankles. The parallel feedback array mirrors serial joint
estimates by index. Motor temperatures are fixed at 25 °C, all joints report
connected and the battery reports 100%. There is no gamepad input. LED requests
are forwarded but have no visible output in the headless test. The vendor SDK
binary, wall-clock scheduling and additional SDK services remain
outside the tested subset.
