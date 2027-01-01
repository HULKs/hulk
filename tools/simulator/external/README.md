# Shared K1 robot interface

HULK runs in process. Each external player runs its own stack in a separate
process and exchanges [Protobuf messages](robot.proto) over a Unix socket.
The simulator owns physics, time and routing. This is an internal HULKs
interface. See the [protocol](PROTOCOL.md) and [validation guide](VALIDATION.md).

## Start a match

Run `./simulator`, click the blue and red team names and press **Start match**.
To skip setup, use the same options with the wrapper or installed `simulator`.
Press **Space** in the window to play. Adding `--seconds` runs headlessly.

```sh
./simulator --vs bhuman --players 5 --field middle
./simulator --vs roboeireann --players 3 --field small
./simulator --home bhuman --vs nubots --players 3 --field small --seconds 90
```

## Team packages

On Linux x86-64, a [working simulator](../README.md#run) and Nix on
`PATH` are sufficient to start the named opponents. The launcher resolves
each selected package once per match, after applying slot overrides. It
checks for x86-64-v3 support before preparing B-Human or RoboÉireann. On
older CPUs, supply a compatible build with `--external-player` for each
affected slot. Opening setup, running HULKs or supplying every slot yourself skips
package preparation.

* [B-Human](../../../nix/simulator/bhuman.nix) includes the 2026 release,
  CompiledNN, SimRobot, ONNX Runtime 1.22.0 and the K1 configuration.
* [NUbots](../../../nix/simulator/nubots.nix) builds the CPU soccer role with
  NUClear, NLopt, fmt, ExprTk and the flake's ONNX Runtime. The package supplies
  all three policies and their YAML. Nix supplies the Python generator,
  `casefy` and Protobuf at build time.
* [RoboÉireann](../../../nix/simulator/roboeireann.nix) builds the 2026 K1
  release with its CPU ONNX Runtime and native walking and kicking policies.
  See [RoboÉireann integration](roboeireann/README.md) for formation selection
  and how to reproduce the autonomous scoring test.

Nix fetches the pinned inputs and builds or substitutes the package on first
use. Worktrees share the store. A link under `target/simulator-teams/` keeps
each selected output alive across garbage collection. Changing a field or
editing Rust code does not rebuild the players. Each player reads its
package's assets and writes its field configuration to a private directory.

The window and terminal show preparation progress for each requested team.
The simulator prepares one package at a time. If Nix has to compile a
dependency, its name appears under the team. The compilation bar counts
Ninja steps for the player itself. Downloads, tests and installation have separate status
messages. A cached package can go straight from checking to ready.

Expand **Build output** for recent diagnostics or press **Cancel** to
return to setup. Terminal progress uses stderr. Redirecting it produces
occasional status lines. Add `--build-log` to stream the full build log.

For a slow first launch, check what Nix plans to compile locally. For example,
the following command lists pending builds and downloads for NUbots.

```sh
nix build --dry-run --no-link --no-update-lock-file --accept-flake-config .#simulator-nubots
```

If `onnxruntime` appears among the builds, check whether your Nix daemon
can use the HULKs cache configured in [flake.nix](../../../flake.nix).
Compiling ONNX Runtime from source can take much longer than the player build.

To prepare packages ahead of time, choose the relevant builds from the HULK root.

```sh
mkdir -p target/simulator-teams
nix build --out-link target/simulator-teams/simulator-bhuman .#simulator-bhuman
nix build --out-link target/simulator-teams/simulator-nubots .#simulator-nubots
nix build --out-link target/simulator-teams/simulator-roboeireann .#simulator-roboeireann
```

This product includes software developed by B-Human (http://www.b-human.de).
This product includes software developed by Nao Devils (https://naodevils.de).
This product includes software developed by RoboÉireann (http://www.roboeireann.ie).
Each package includes its notices in `share/licenses`.

## Run a mixed match

Choose `hulks` (default), `bhuman`, `nubots` or `roboeireann` with `--home` and `--vs`.
On Unix, override individual slots with trusted local executables.

```sh
./simulator --vs bhuman --players 3 --field small --external-player opponents/1=./player
```

* Slots `hulks/1` through `hulks/5` use team 24. Slots `opponents/1` through
  `opponents/5` use team 5. Each has a private socket and process. Duplicate
  and out-of-lineup assignments fail. Rosters stay fixed during a mixed match.
* Executable paths resolve from the launch directory. `--external-cwd` sets
  the working directory for custom clients. Returning to setup keeps overrides
  until the window closes. Only named team choices persist on disk.
* `--external-timeout-ms` sets the wall-clock reply deadline for all external
  slots. Defaults are 1000 ms, or 15000 ms for named NUbots players.
* All three teams use [synthetic detections](PROTOCOL.md#synthetic-camera-detections).
  NUbots receives objects and intersections. B-Human, RoboÉireann and custom
  clients also receive field markings by default. Only B-Human and custom
  clients can request ground truth with `--world`.
* Recording, `--profile` and [Twix](../README.md#connect-twix) apply to HULK.

### Play on any field

`--field middle` selects `--location hsl_middle --division middle`. Choose
any location under `--parameter-root` and set division and rules independently.

```sh
./simulator --vs nubots --robots 2 --opponents 3 --location leipzig --division small
```

* All stacks use the resolved dimensions. Use `--ball location` for the
  field radius or select `mini`, `size3`, `size4` or `size5`. Each player
  receives nominal team-relative walk-in poses in `Setup.walk_in` and a private
  `SIMULATOR_CONFIG_DIR` on every launch. Changing fields needs no rebuild.
* The automatic referee advertises the larger lineup size up to the division
  limit. Each side's unused slots are substitutes, so a 2v3 advertises three
  slots with the third home player marked as a substitute. Set
  `--division small|middle|large` and `--advanced true|false`.
* With `--referee external`, configure the HSL GameController for teams 24 and 5,
  mark unused slots as substitutes (penalty 13 in v20) and match the lineups.
  The simulator receives UDP on 3838 and sends returns to 3939. Packet order
  sets the [world frame](PROTOCOL.md#match-traffic-and-acknowledgments).

Run the [field tests](../src/external/tests/soccer.rs) with the packaged players.

```sh
nix develop .#external --command cargo test --locked --release -p simulator --lib \
  external::tests::soccer::autonomous_match_locations -- --ignored --test-threads=1 --nocapture
```

## Run one external player

Use `--external` for a headless motion test. The player starts in Damping at
time zero with body measurements only. The [head turn](head_turn.py) checks
both yaw targets over 500 ticks. From the HULK root, use the [simulator
prerequisites](../README.md#run), protoc and Python 3.11+ with compatible protobuf.

```sh
bindings=$(mktemp -d)
protoc -Itools/simulator/external --python_out="$bindings" tools/simulator/external/robot.proto
export PYTHONPATH="$bindings${PYTHONPATH:+:$PYTHONPATH}"
./simulator --external tools/simulator/external/head_turn.py --seconds 1
```

### Direct Python client

Use [k1.run](k1.py) as in the [motion](head_turn.py) and [match](match_probe.py)
clients. Initialize from `Setup`, advance the robot clock from `sample.time_ns`
and return one actuator reply per sample. Slower policies can reuse targets.
The client handles framing, version, joint order, sequencing and shutdown.

### Booster C++ motion client

Point `K1_EXTERNAL` at this directory and install the Protobuf C++ package and
compiler. Link the simulator build of the player to the [adapter](booster/CMakeLists.txt).

```cmake
add_subdirectory("${K1_EXTERNAL}/booster" k1-sdk)
target_link_libraries(my_player PRIVATE k1-booster)
```

Include `<booster/simulator.hpp>`. Call `booster::sim::connect()` for identity,
register channels on the control thread and call `ready()`. While `receive(timeNs)`
succeeds, set the robot clock, call `dispatch()`, run motion and call `reply()`.
Close channels before `stopped()`. See the [motion fixture](bhuman/motion.cpp)
and [match API](PROTOCOL.md#match-traffic-and-acknowledgments).

* Use `b1::kJointCntK1` and `b1::JointIndexK1` for 22 serial motors. Check
  `Write` for rejected parallel or wrong-size packets. DDS settings have no effect.
* Subscribe to `rt/low_state`, `rt/device_gateway` and `rt/button_event` or
  `rt/button_even2`. The `rt/remote_controller_stat2` channel has no events.
  Publish `LowCmd` to `rt/joint_ctrl`. Factory users must keep the `ChannelPtr`
  alive. A second channel for the same topic and direction replaces the first.
* Request Custom with `ChangeMode` and supply a target by the first Custom
  reply. `GetMode` reports the last observed mode. Mode changes clear targets.
  Commands expire at 20 ms of simulated age by default. This is a simulator
  setting. Use `connect(std::chrono::milliseconds(2))` for fresh targets every tick.
* For 50 Hz workers, publish an initial target, then use a `booster::sim::Timer`
  per worker with `while (timer.waitFor(20))`. After callbacks, `dispatch()`
  waits for due workers to wait again or destroy their timers. Never wait in
  callbacks or on the control thread. Stop returns false. On errors, call
  `stopTimers()` before joining workers and `reportError(e.what())` to report
  the failure. See the [threaded client](booster/tests/probe.cpp).

#### Check SDK compatibility

Run [the CI checks](check.sh) for the pinned SDK publisher and subscriber,
K1 runtime tests, Python client and mixed match transport.

```sh
nix develop .#external --command tools/simulator/external/check.sh
```

#### Test your own 50 Hz walking client

For the [walking trial](nubots/README.md#pass-conditions-and-result), request
Custom before the first sample. Publish at 0 ms and every 20 ms, replying
every 2 ms. Stand for 2 s, walk forward at 0.45 m/s for 4 s, then stop for 2 s.

```sh
nix develop .#external --command env K1_WALK_CLIENT=/absolute/path/to/your/player \
  K1_WALK_CWD=/absolute/path/to/your/configuration cargo test --locked --release -p simulator \
  --features external --lib external::tests::motion::walk_and_stop -- --ignored --exact --nocapture
```
