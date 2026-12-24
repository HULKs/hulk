# Control a local match over MCP

Use the same [assets and runtime](README.md#run) as the headless simulator.
Set your MCP client's stdio command to the absolute path of `simulator-mcp`
in the checkout root. The launcher builds with the optional `mcp` feature
and selects that checkout even when the client starts elsewhere. The binary
accepts the same `--repository-root` and `HULK_DEFAULT_ROOT` as the simulator.
Run `cargo build --locked -p simulator --features mcp --bin simulator-mcp` first
if the client's startup timeout is too short for a cold build.

The server owns one local match at a time. Each match runs in a child process
with its own automatic referee. Use `tools/list` for the input and output schemas.
Successful tool calls return `structuredContent`. Check `isError` before using it.

## Inspect a motion trace

Call these tools in order, replacing `S` with the returned `session_id`.
The examples show the tool arguments.

| Tool | Arguments |
| --- | --- |
| `simulator_start` | `{"request_id":"start","opponents":1,"record":true}` |
| `rosz_graph` | `{"session_id":"S","robot":"hulks/1","filter":"motion_inference"}` |
| `rosz_schema` | `{"session_id":"S","kind":"topic","robot":"hulks/1","topic":"motion_inference/trace"}` |
| `rosz_observe` | `{"session_id":"S","robot":"hulks/1","topic":"motion_inference/trace"}` |
| `simulator_control` | `{"session_id":"S","request_id":"step","action":{"kind":"advance","steps":100}}` |
| `rosz_read` | `{"session_id":"S","robot":"hulks/1","topic":"motion_inference/trace","path":".dropped_records","wait_ms":500}` |
| `scene_read` | `{"session_id":"S"}` |
| `rosz_unobserve` | `{"session_id":"S","robot":"hulks/1","topic":"motion_inference/trace"}` |
| `simulator_control` | `{"session_id":"S","request_id":"stop","action":{"kind":"stop"}}` |

Start defaults to one HULK, the `incheon_small` field, the `motion_behavior`
[profile](PROFILES.md) and recording disabled. Use `simulator_status` with
the session ID to get the player names, step count, simulation clock, match
state and recording directory. Stop to finalize [recordings](README.md#parameters-and-recording)
and inspect each player's summary for dropped samples and errors. Closing stdin
also shuts the match down. A worker crash loses the live session. Start a new
match on the same connection.

## Change a match

Give each mutation a unique `request_id`. Retrying the same arguments returns
the original result for the most recent 64 mutations in this match. The stop
reply is available until the next start. Send one request at a time. Pause and
stop can interrupt an advance or a pending observation read. A parameter write
may already have taken effect when cancelled. Check its revision before retrying.

- `simulator_control` accepts `pause`, `resume`, `set_speed`, `advance` and `stop`.
  Advance from pause by 1 to 1,000,000 ticks. It pauses again on completion,
  cancellation or timeout. Check `advanced_steps` and `stop_reason`. The wall
  timeout defaults to 30 seconds and can be set up to 60 seconds with `timeout_ms`.
- `scene_edit` requires pause and the latest scene revision. For example, use
  `"action":{"expected_revision":0,"edit":{"kind":"move_robot","robot":"hulks/1","xy":[1,0],"yaw":0}}`.
  Positions use metres, Z points up and yaw uses radians. Use the ball IDs from
  `scene_read`. After `reset_robot`, advance time to run the robot startup sequence.
- `simulator_input` accepts referee calls such as `"action":{"kind":"referee","call":"stop_play"}`,
  whistles, and body button gestures. Controller inputs require a running match
  and disconnect after 1 to 5000 milliseconds of wall time.
- `rosz_parameter_read` accepts a robot, node and optional parameter path. For
  example, read `ball.interception.maximum_ball_distance` on `behavior_node`.
  With the returned revision, send `rosz_parameter_write` an action like
  `{"robot":"hulks/1","node":"behavior_node","path":"ball.interception.maximum_ball_distance","expected_revision":0,"change":{"kind":"set","value":3.25}}`.
  Writes only affect this player's temporary layer. Use `{"kind":"reset"}` and
  the new revision to remove the override. Headless matches keep ball physics
  fixed. Edit the simulator ball parameters before starting a match.

## Read live data

Arm a topic before stepping. Some publishers only emit data while observed.
Physics can finish before robot outputs arrive. For a fresh latest sample,
pass the last sample's `id` from the same subscription as `after_id` and set
`wait_ms` up to 5000.
An empty sample list means no matching sample was available by the deadline.
For a source-time window, use `window_ns` instead, for example `[0,200000000]`
for the first 200 ms, inclusive. Timestamps in responses are decimal strings.
Use `path` to select a ROS-Z field such as `.dropped_records` on `motion_inference/trace`.

Up to 32 subscriptions retain at most 1024 samples or 4 MiB each. Reads return
up to 256 samples and ROS-Z replies are limited to 512 KiB. If `truncated` is
true, narrow the window or select a smaller field. If `coverage.source` is
`RetentionLimited`, older samples have already been discarded. Check
`diagnostics` for source errors. Unobserving releases the retained data.
Live queries cannot retrieve unobserved history from MCAP.

## Verify

Run the stdio tests with the simulator assets and loopback networking available.

```sh
cargo test --locked -p simulator --features mcp --test mcp -- --include-ignored --test-threads=1
```
