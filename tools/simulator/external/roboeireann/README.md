# RoboÉireann K1

Choose **RoboÉireann** on either side in setup or run a match from the HULK root.

```sh
./simulator --vs roboeireann --players 5 --field middle
./simulator --home roboeireann --vs bhuman --players 3 --field small
```

[The package](../../../../nix/simulator/roboeireann.nix) pins the
[2026 code release](https://github.com/roboeireann/RoboEireannCodeRelease/tree/2e81de97423d1e4023bc71c3010712751eff651f).
Like B-Human, it requires x86-64-v3. The first launch prepares the selected
[team packages](../README.md#team-packages) through Nix.

## What runs

Each process loads RoboÉireann's Motion and Cognition graphs. The
[adapter](player.hpp) uses hardware mode for joint interpolation, supplies
a startup STAND hold and requests Prepare once. GameController packets
queue until the simulated K1 acknowledges Prepare. The native provider
then controls the mode and sends serial motor targets every 2 ms.

The release shares the B-Human framework, so the two builds reuse the
[worker](../bhuman/soccer.cpp), [percept conversion](../bhuman/perception.cpp)
and [transport](../bhuman/transport.cpp). They link different upstream code,
policies and configurations. At 50 Hz the Upper camera graph converts
simulated image coordinates to native percepts. RoboÉireann handles
localization, ball tracking, role selection, team messages and kicks.
There are no rendered images, vision network calls or world observations.
The walking policy uses the release's CPU ONNX Runtime.

The worker selects the release's 3v3 tactics for up to three advertised
players per team and its default 5v5 tactics for four or five. It sets
the actual player limit and overlays field dimensions, camera geometry,
ball size and walk-in poses in a private directory. Player 1 is the
goalkeeper, so choose three or five players to see the intended attack.

## Run the match checks

```sh
nix develop .#external --command cargo test --locked -p simulator --lib -- \
  roboeireann_detections autonomous_match_roboeireann autonomous_match_locations_roboeireann \
  --ignored --nocapture --test-threads=1
```

These [tests](../../src/external/tests/soccer.rs) cover an unopposed attack,
two halves against NUbots and walk-in localization on every bundled field.
The scoring test checks the players' own GameController reports against
host measurements. It requires a goal within 90 simulated seconds, a 90th
percentile position error under 50 cm per player and a median close ball
error under 2 cm. Both field players must see the ball. The goalkeeper can
be screened by the players ahead.

In a 3v3 HSL Small test against NUbots, all six players reported recent ball
sightings in both 60-second halves and switched sides at halftime. The game
ended 0–0. In the second half, RoboÉireann player 3 was penalized for illegal
positioning and player 1 for leaving the field. The test checks the match
lifecycle and sensor reports. It does not require penalty-free play.
