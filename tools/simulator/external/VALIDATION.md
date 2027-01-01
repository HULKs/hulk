# Checking the K1 integration

Use the [setup guide](README.md) for prerequisites and client paths. All
checks run locally. Keep match traffic, camera detections, body feedback
and privileged world data separate. Compare against host measurements
without sending those measurements to a player in a detection-only trial.

## What to check

| Area | Pass condition |
| --- | --- |
| [Driver and clock](../src/external/tests.rs) | One reply per advancing 2 ms tick. Pause freezes time, reset replaces the session, invalid and stale replies fail and children exit. |
| [SDK client](README.md#check-sdk-compatibility) | The pinned publisher and subscriber examples build. Mode transitions, threaded publishing, expiry and reset pass. |
| [B-Human standing](bhuman/README.md#standing) | The native 2026 `BoosterProvider`, with only build, clock and hardware adaptations, stands unaided for 60 consecutive simulated seconds without reset, fall or emergency stop. |
| [B-Human motion](bhuman/README.md#walking-and-recovery) | Walk, pause, recover from both falls and repeat at 4×. Compare all 22 measured joint angles every 2 ms. |
| [NUbots motion](nubots/README.md#walking-trial) | The native policy walks and stops. [NUClear timing](nubots/soccer/timing.cpp) also covers delayed reactions, pauses and two playback rates. |
| [Match traffic](../src/autoref/tests.rs) | Exercise 1v1 buttons, whistles, penalties and halftime. Check 5v5 isolation, identity and budget accounting. [External controller tests](../src/external/tests.rs) also check side changes and malformed packets. |
| [Camera geometry](../src/external/tests/soccer.rs) | Head rotation and occlusion change the detections. All three teams recover surveyed landmarks within 1 mm. |
| [B-Human soccer](bhuman/README.md#autonomous-soccer) | Three players score unopposed with the world model and again with detections alone. Each player's 90th percentile position error stays below 10 cm and 50 cm respectively. |
| [RoboÉireann soccer](roboeireann/README.md) | Three players score unopposed with detections. Check the field players for recent sightings, all players for position error below 50 cm at the 90th percentile and close ball reports for median error below 2 cm. |
| [Field coverage](README.md#play-on-any-field) | All three teams load every bundled field. Each player reports a pose within 30 cm of the physical pose in the first three seconds. The test rotates ball and competition settings. |
| [Autonomous 3v3](nubots/README.md#autonomous-3v3) | All six players enter play in both 60-second halves on HSL Small, switch ends and report recent ball sightings using detections alone. The score is descriptive. |

NUbots can still lose localization after a fall or a referee placement.
The [recovery checks](nubots/README.md#localization-and-recovery-checks)
include a forward push and a recorded side pose that can leave the robot down.
A completed match does not establish reliable recovery or relative playing strength.

## Running the checks

The `external` development shell prepares **all three** packages and sets the
`K1_*_CLIENT` and `K1_*_CWD` variables for Cargo tests. It also provides the
pinned Booster SDK examples. Each team builds its own projection test.
The Rust test sends the same camera frames to all three projection clients
and checks each result against the surveyed target.
Run from the HULK root on Linux x86-64 with x86-64-v3 support.

```sh
nix develop .#external --command tools/simulator/external/check.sh
nix develop .#external --command tools/simulator/external/check.sh --full
```

The first command runs the external simulator CI job's checks, including
the SDK, Python client, Rust transport, camera projection and NUbots walking
fixture. The job skips package preparation and tests when the simulator and
its selected inputs are unchanged. The second command runs
the complete external suite in release mode, including B-Human standing,
motion and soccer, RoboÉireann scoring, goalkeeper localization and autonomous
matches. For individual tests see the [B-Human](bhuman/README.md#reproduce-the-tests),
[NUbots](nubots/README.md#autonomous-3v3) and [RoboÉireann](roboeireann/README.md) guides.

## Performance checks

Use the [release benchmarks](../README.md#measure-driver-performance) for one
HULK and HULK 5v5. Compare against the same base with the same measurement
loop, assets, compiler and feature set. Alternate fresh processes on an idle
machine. The first 1,000 ticks warm up the stack. The next 10,000 cover
20 simulated seconds on HSL Middle with `motion_behavior`, the automatic
referee and recording off. Speed is simulated seconds per wall second.

### Mixed match performance

On Linux, set `K1_MATCH_TEAM` to `bhuman`, `nubots` or `roboeireann`. The [benchmarks](../src/benchmark.rs)
use the normal team launcher and synthetic detections. Team preparation finishes
before startup timing begins. CPU time includes the host and players. Each
tick's wait metric measures the longest player wait. These runs measure the
opening of a match, including physics, perception, motion and communication.

```sh
export K1_MATCH_TEAM=bhuman
cargo test --locked --release -p simulator --features external --lib simulation::benchmark::mixed_1v1 -- --ignored --exact --nocapture
cargo test --locked --release -p simulator --features external --lib simulation::benchmark::mixed_5v5 -- --ignored --exact --nocapture
```
