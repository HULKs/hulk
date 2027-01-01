# K1 player protocol

The [schema](robot.proto) defines messages for a single local player.
See the [setup guide](README.md) to start a client or run a match.
The [timing contract](#external-transport-and-timing) applies to both the
[Booster adapter](README.md#booster-c-motion-client) and
[direct clients](README.md#direct-python-client).

## Channels

| Channel | Simulator to player | Player to simulator |
| --- | --- | --- |
| Body, every 2 ms | Timestamp, current mode, 22 serial joint samples, IMU, ordered button edges | Damping, Prepare or Custom, motor targets and optional RGB LED |
| Match, when available | Original GameController datagrams, teammate datagrams, whistle detection times | Return datagrams, outgoing team packets and acknowledgments for penalties and halftime |
| Camera, requested cadence | Capture time, pinhole intrinsics, pixel boxes and visible markings | No perception output required |
| Optional world, requested cadence | Self pose, optional match ball with velocity, other players with identity, pose and upright state | No perception output required |

Use the [serial order](k1.py) in both directions. The host maps the
[model joint names](../src/robot_io.rs) once. A team maps the advertised names
to its indices at startup. Joint coordinates are radians, rates are per second,
torques are N·m and distances are metres. The IMU uses the body axes with X
forward, Y left and Z up. Preserve its measured yaw when field sides switch.

Custom requires 22 finite commands. Reject negative gains. Apply
`tau + kp * (q_target - q) + kd * (dq_target - dq)` and clamp the **result**
to the model actuator range. A pure torque request
uses zero gains. Mode changes clear previous targets. Damping and Prepare use
the existing [simulated controllers](../src/simulated_sdk.rs) and take no targets.
The SDK adapter mirrors serial estimates in the parallel feedback array for
clients that index it and reports a fixed 25 °C motor temperature. The model has no parallel ankle linkage,
thermal simulation or vendor walking controller.

World data is off by default. Both the match host and the client must opt in.
A period of 10 delivers a frame on steps 0, 10, 20, … at 50 Hz. Absence of a
frame means no update. Absence of a ball **in a frame** means no match ball.
Coordinates use field centre as origin with +X toward the opponent goal and
+Y to the left. The host rotates positions, headings and velocities together at
the side change. The [physics loop](../src/simulation.rs) captures player poses
and ball state on demand, independently of camera frames. The position is
the midpoint between the two foot frames projected onto the field, matching
the simulator's ground frame. Yaw follows the trunk's forward axis. A robot
is upright when its trunk tilts less than 45° from vertical.

### Synthetic camera detections

If `Setup.camera_available` is set, request a frame every N advancing steps
with `Ready.camera_every_n_steps`. Zero disables the stream. For example,
`k1.run(path, initialize, camera_every_n_steps=10)` gives 50 Hz starting on
step zero. A missing frame means no update. An empty frame means nothing
was visible. Capture uses the same pre-integration state and simulation
timestamp as the body sample. Each relaunch negotiates both streams again.

Use `Ready.camera_features` to select which parts of the frame to generate.
This field only applies when `camera_every_n_steps` is positive. Omit it for
the lineup default. B-Human, RoboÉireann and custom clients get `ALL`. Named NUbots
players get `OBJECTS_ONLY`. An explicit selection overrides the default.

| Selection | Contents |
| --- | --- |
| `ALL` | Objects and markings |
| `OBJECTS_ONLY` | Ball, robots, posts, penalty marks and L/T/X intersections |
| `MARKINGS_ONLY` | Field lines, centre circle and turf edges |

Unrequested lists are empty. All three modes keep the same timestamp,
intrinsics and frame cadence. For 50 Hz objects without marking rays, use
`k1.run(path, initialize, camera_every_n_steps=10, camera_features=wire.OBJECTS_ONLY)`
in Python with `import robot_pb2 as wire`, or
`booster::sim::ready(0, 10, booster::sim::CameraFeatures::ObjectsOnly)` in C++.
Regenerate the bindings before using the new field. An older host may
ignore it and send a full frame.

The [camera](../src/external/camera.rs) projects through the moving MuJoCo
head camera and checks visibility with scene rays. Coordinates are in pixels,
right and down from the top left. Use the supplied width, height, focal lengths
and principal point with the team's own head and torso estimate.

* Use box centres for the ball, penalty marks and L/T/X landmarks. Use bottom
  centres for posts and robots. Bounds can extend beyond the image to preserve
  those anchors. Robot boxes approximate upright or fallen silhouettes and
  carry the field player or goalkeeper colour from the latest GameController
  packet. Before the first packet, home defaults to blue and away to red.
  Boxes contain no player number. Native and external players use the same
  ground anchors, dimensions and visibility checks.
* Line, circle and turf-edge samples form separate visible polylines. Gaps
  indicate occlusion or the image edge. There are no global landmark IDs,
  camera extrinsics, field poses or ball velocities. Only HULK applies its
  associator's landmark cap.
* Object boxes use the same seeded pixel noise and dropout model as HULKs.
  Both `observations.pixel_noise_std_dev` and
  `observations.detection_dropout_probability` default to zero. External
  cameras use the first HULKs player's live settings or, in external-only
  matches, the layered simulator parameters at startup. Noise and dropout
  leave calibration, marking polylines and ground truth unchanged.
* There are no rendered images, detection networks, microphone samples or
  simulated detector latency in this stream.

## External transport and timing

Exchange one sample and one matching reply
for every advancing 2 ms tick (500 Hz). The initial control is Damping. A reply
to sample N sets the control for tick N+1. A slower policy may explicitly resend
its last target in a fresh reply on intervening ticks. For example, a 50 Hz
policy computes every tenth sample and answers all ten. No implicit host hold,
catch-up burst or command from a prior mode or session is allowed.

Use `Sensors.time_ns` for robot time, timer deadlines, sensor ages and controller
scheduling. Its origin is arbitrary. Playback speed affects wall time only.
A pause freezes robot time and sends no new samples. Finish any outstanding
exchange, then suspend robot timers and frame watchdogs. Resume one tick later
in simulation time. Reset starts a fresh sequence at the current simulation
time. Only process supervision and I/O deadlines use wall time.

Use versioned Protobuf messages over one private Unix stream per local player.
Pass the socket path in `SIMULATOR_SOCKET`. Prefix each message with its payload
length as a four-byte unsigned big-endian integer. Reject lengths outside
1–1,048,576 bytes before allocating. Keep stdout and stderr available for logs.

1. Send `Setup` at sequence 0 with protocol version 1, identity, joint names,
   field dimensions, walk-in slots, timestep, match and camera availability
   and world permission. `players_per_team` is the larger lineup size capped
   by the competition limit, matching the built-in GameController. Zero
   means unspecified. This is a startup hint for choosing formations.
   Use live GameController packets for substitutions and penalties. Require
   a compatible `Ready` and reject unavailable capabilities before joining physics.
2. Send one `Sensors` request per advancing tick. The first sample can have a
   nonzero timestamp. Subsequent samples advance by 2,000,000 ns. The reply
   echoes the sequence and supplies the next control. Dispatch all players
   before waiting for replies. Never wait on a socket while holding the physics
   lock. Validate replies before applying controls or forwarding packets.
3. Pause sends no ticks. Queue button edges and match events until resumed.
   Use bounded queues and wall-clock deadlines for outstanding exchanges only.
   A disconnect, invalid reply or timeout stops advancement with a player-specific
   error. Never silently replay an old command. A slow player limits match speed.
4. Send `Stop`, expect `Stopped` and reap the child with a bounded wait. A reset
   starts a new process and socket, clears queued packets and starts again at
   sequence 0. The socket lifetime identifies the player instance.

The host allows 10 wall seconds each for connection and setup. Sensor replies
default to one second, or 15 seconds for named NUbots players. For debugging,
pass `--external-timeout-ms 60000` to allow a minute per sensor exchange.
The headless simulator also stops if its clock stalls for 30 seconds plus
the longest active reply deadline. All players receive requests concurrently.

Ending the match gives pending exchanges 50 ms to finish. The host terminates
interrupted clients directly because it cannot send `Stop` mid-frame. For
other clients it allows one second each for `Stopped` and exit. On reset,
the host can replace a player
that times out during shutdown only after terminating it and confirming it
has exited. Protocol errors, nonzero exits and final shutdown failures still
fail the trial.

## Match traffic and acknowledgments

`Setup.match_available` tells the client when to expect `Sensors.match` on
every advancing step, including steps with no events. Pass the original
GameController and team datagrams to your existing codecs. Whistle entries
are detection times in simulation nanoseconds. Button edges stay in
`Sensors.buttons`. A pause queues events without advancing the robot clock.

Return a `MatchOutput` in the same reply as your actuators. Each field has
a specific lifetime.

* Send one optional GameController v4 return per step. The host checks its
  team and player against the assigned slot. Each team packet is one opaque
  UDP datagram. The [team relay](../src/network.rs) delivers it to native
  and external teammates, excludes the external sender and forwards
  one copy to the referee for accounting. Oversize HSL messages still reach
  the referee for the illegal-communication rule. Only HULK playing as
  team 5 gets the [team 24 translation](../src/network.rs).
* Report `penalized` while the robot acknowledges the penalty. Report
  `second_half_initialized` once the robot has processed second-half Initial.
  The automatic referee waits for all players to acknowledge before Ready.
  An omitted `MatchOutput` leaves the previous flags unchanged and sends no
  packets. A motion-only client cannot complete halftime on its own.
* The automatic referee resets all robots and relaunches external clients
  when they switch ends. Old
  buttons, datagrams, whistles, acknowledgments and targets are cleared.
  Team and player numbers stay fixed. The new session begins in Damping
  at the current simulation time and negotiates perception again.
* With an external GameController the host follows the team record order in
  the latest valid HSL v20 packet delivered on that step. This changes the
  team-relative world frame without restarting the client. The IMU and
  camera remain in robot coordinates.
* Incoming queues keep the latest 64 datagrams per channel, up to 400,000
  bytes per queue, and 64 whistle times. A full 64-edge button queue reports
  an error. Each reply may send up to 64 team packets of at most 65,507 bytes
  each, subject to the frame size limit. All players capture inputs before
  the host forwards any external reply for that tick. UDP delivery is asynchronous.

For C++, link `k1-match-api` and include
[`<booster/match.hpp>`](booster/include/booster/match.hpp). Check
`setup.matchAvailable`, `setup.cameraAvailable` and `setup.worldAvailable`.
Read dimensions with `field()` and the walk-in lineup with `matchSetup()`
before calling `ready(0, 10)` for 50 Hz camera detections or `ready(10)` for
50 Hz world data. Between `receive` and
`reply`, use `booster::sim::sensors()` for the current Protobuf input and
`reply(output)` to send a `MatchOutput`. The [B-Human player](bhuman/soccer.cpp)
demonstrates both modes.

## One interface, two drivers

[Team](../src/team.rs) binds a [control cycle](../src/driver.rs) per slot.
[HULK](../src/robotics.rs) keeps its in-process publication workers, ROS-Z,
recording and Twix. Only [external players](../src/external/mod.rs) use this
wire protocol. The first HULK player supplies live ball parameters. With
only external players the host loads the parameter layers once at startup.

The [physics loop](../src/simulation.rs) overlaps integration with body
publication, then [collects replies](../src/external/pending.rs) outside the
physics lock. It preserves cycles across scene rebuilds and discards pending
commands on reset. Each driver supplies controls, penalty status and halftime
acknowledgments to the host.
