# Twix

Twix is the ROS-Z debugging UI.

Run it from the repository with:

```bash
./twix /42
```

The positional namespace is optional.
If provided, it must be an absolute ROS-Z namespace such as `/42`; bare values such as `42` are invalid.
If omitted, Twix uses the last stored namespace and then falls back to `/`.

To specify Zenoh connection endpoints, pass `--connect` once per endpoint:

```bash
./twix /42 --connect tcp/10.0.24.42:7447 --connect tcp/10.0.24.43:7447
```

Twix uses the file passed to `--config` or, if that option is absent, the file named by `ZENOH_CONFIG`.
If neither is set, Twix uses Zenoh's native defaults.
`--connect` replaces the configured `connect.endpoints` list without changing other settings.
With the default peer mode, Zenoh tries to connect to every listed endpoint. In client mode, the endpoints are alternatives.

To select client mode, save a native Zenoh configuration, for example `robot-client.json5`:

```json5
{ mode: "client", connect: { endpoints: ["tcp/127.0.0.1:7447"] } }
```

```bash
./twix /42 --config robot-client.json5
```

To start with one blank workspace instead of restoring the saved session, run Twix with `--clear`.
User presets are retained.

Twix checks the local repository version at startup and warns when the running binary is older than the checked-out `tools/twix/Cargo.toml` version.
Use `--repository-root <path>` to point that check at a different checkout.

## Workspaces and presets

Workspaces are named groups in one shared docking layout.
Every tab bar uses the same controls and drag-and-drop behavior.
Drag a panel to the outer tab bar, drag an entire workspace into another tab group, or drop beside a group to split the layout.
Moving panels preserves their live state and unfinished edits.
Hover over a tab while dragging to reveal its contents.

Click **+** in any tab bar to search panel types, bundled layouts, and user presets.
The outer tab bar also offers **Blank workspace**.
Search is focused immediately; use the arrow keys and Enter to open a layout, or Escape to cancel without creating a tab.
Click a tab to switch, or right-click its title to rename it.
The close icon or middle-click closes a panel or an entire group immediately, discarding its current state.
Closing the final panel leaves a fresh Text panel.

The **+** picker contains bundled layouts (**Overview**, **Vision**, **Parameters**) and your saved layouts.
Opening a preset inserts a fresh copy into the chosen tab group, leaving existing panels intact.
Changes affect only that working copy.
Right-click any panel or group and choose **Save as preset…** to save that subtree; an existing name changes the action to **Overwrite**.
The name editor is focused immediately and stays open while editing.
The trash icon beside a user preset in the **+** picker deletes it after confirmation; open copies are unaffected.
The save dialog selects its name field immediately; type a name and press Enter to save, or Escape to cancel.

Presets include nested groups, names, splits, active tabs, focus, and panel settings.
Namespace, router, and theme remain global.
The whole docking layout is autosaved and restored on restart.
Named groups retain their identity when moved or reduced to one child.
Only saved panel settings are restored, not live samples or unfinished parameter value edits.
Sessions and presets use the same saved layout format.
An unreadable session opens a blank workspace and displays an error; the original data is preserved under `workspace_session_recovery` in eframe storage when the new session is saved.

User presets are JSON files in `dirs::config_dir()/hulks/twix-ros-z/presets/` (`$XDG_CONFIG_HOME/hulks/twix-ros-z/presets/` on Linux, defaulting to `~/.config/hulks/twix-ros-z/presets/`).
To contribute a bundled preset, save it through the UI, copy the file to `tools/twix/presets/`, and register it in `tools/twix/src/presets.rs`.
Bundled files are embedded in the binary.
Validation checks the tree structure before constructing any panels.
Run `cargo test -p twix --bin twix` for preset validation, session, and headless layout tests.
These cover bundled presets, file operations, picker dialogs, and layout rendering and round trips.

## Panels

Choose a panel from the **+** picker.

| Panel | Purpose |
| --- | --- |
| Text | Display a topic's latest payload or a selected field as JSON. |
| [Image](#image-overlays) | Display camera frames from an `Nv12Image` or ROS `Image` topic, defaulting to `inputs/left_image`. |
| Map | Display field or ground views with selectable layers for robot pose, balls, obstacles, and paths. |
| [3D Map](#3d-map) | Display the field, articulated K1 robot, ball, camera, and field-mark associations. |
| Parameter | Discover nodes with remote parameter services, display snapshots or selected paths as JSON, and write selected paths to active layers with revision checks. |
| Audio | Display microphone spectra and a waterfall for the selected channel, defaulting to `audio_spectrums`. |
| [Plot](#plot-panel) | Compare numeric topics or fields over time. |
| [Timeline](#mcap-timeline) | Seek and play back an MCAP recording. |

## 3D Map

Select **3D Map** in the panel selector. Its **Layers** menu independently toggles the field, articulated K1 robot, ball, camera frustum/image plane, and field-mark associations. Drag with the left mouse button to orbit, drag with the right button to pan, and scroll to zoom. Layer settings are saved with the layout.

The **Ball** layer draws the ball at the field position reported by `ball_state`, using the radius from the field dimensions. If either is unavailable, the ball is hidden.

With the robot, camera, or associations enabled, Twix chooses the scene time from camera images (if enabled), field-mark associations (if enabled), then localization estimates, in that order. With just the field, the ball, or both enabled, it uses the latest timestamp from field dimensions and, if enabled, `ball_state`.
Live looks back 500 ms and favors nearby localization, matching camera kinematics, and exact association matches for enabled layers. If no preferred source has a recent sample, Twix uses the newest sample across all active inputs.
Replay uses the latest sample at or before the cursor from the first available source in that order. If none is available, it uses the newest sample at or before the cursor across all active inputs.

The robot uses the available `robot_kinematics` sample closest to the scene time, before or after it, regardless of age. If no sample is available, Twix uses fixed offsets for the robot's links instead of measured joint positions.

As in Projected Field Lines, Twix uses a tracking pose from the epoch and generation at the scene time. Within 100 ms it prefers an exact match, then the first valid estimate after that time, then the last before it.
The camera uses `head_to_left_camera_pixel` and `robot_kinematics` at exposure time, with a maximum interpolation gap of 200 ms.
Field-mark associations use the calibration and extrinsics embedded by the matcher, so they also work with the camera layer disabled. They must match the scene time, tracking epoch, and generation exactly. Missing associations leave the camera and robot visible.

K1 meshes are compiled into Twix; no mesh files or source checkout are needed at runtime. The panel requires a WGPU adapter supporting at least nine storage buffers per shader stage.

## Topic and field selection

The Text and Plot panels' **Topic** inputs accept both a topic and a nested field path.
In Text, enter just the topic to display its whole message, or append a field path with a dot and press Enter:

- `detected_objects` selects all detections.
- `detected_objects[2].bounding_box.confidence` selects the third detected object's confidence.
  Arrays and sequences use zero-based indices, and paths can continue through nested structs and arrays.
- `status.state::Walking.speed` selects a field in an enum variant's payload.
  The selected value is unavailable while another variant is active.
- `topic."field.with.dots"` selects a field whose name contains punctuation.
  Field and variant names can be JSON-quoted.

Topics and fields autocomplete in the same input.
Array completions include templates such as `detected_objects[...]`.
Selecting a template highlights `...` so you can replace it with an index, move past the closing bracket, and continue into the element's fields.
Templates also work when the current array is empty.
For a topic whose root is an array, use `topic[2]`.

Press **Ctrl+F** to focus and select the topic input in the active Text, Image, Audio, or live Plot panel.
In Plot, this focuses the first line; adding a line focuses its own input.
Press **Ctrl+Space** or **Arrow Down** in a completion input to open its dropdown, including when the input is empty.
Clicking the input or typing also opens suggestions; tabbing into it does not.
Arrow Down also highlights the first suggestion.
Use the arrow keys to choose a completion and Enter to apply it.
**Tab** and **Shift+Tab** move between controls without accepting a suggestion; **Escape** dismisses suggestions.
The input keeps focus with the cursor after the completion, so you can continue typing the path.

Present optionals are unwrapped when continuing through a path.
Absent optionals and missing sequence elements appear as unavailable values; invalid paths show an error.
In Text, selecting an optional or enum itself displays its full value.
Map entries are not traversable in this first version, but Text can display the whole map.

Field completions use the schema from the latest received sample of the selected topic, including fields in absent optionals and inactive enum variants.
Select a topic first to browse its fields, or enter a full path directly.
Sequence index suggestions use the current length and show at most 64 indices; larger indices can be entered manually.
Changing the field does not reconnect the topic subscription.
Layouts save the topic and field path separately and restore them into the combined input.
The saved field path keeps its leading separator, for example `.inner[2]` or `[0].x`.
For topic names containing dots, the longest matching discovered topic takes precedence when separating topic and field path.

## Plot panel

Enter a numeric topic or field in the **Topic** input, for example `detected_objects[2].bounding_box.confidence`.
Use **Add item** to compare several sources on the same axes, and hover over a line to see its values.
Each item's style button switches between a line and individual samples, and its info button shows the item's status and any selection problem.
Gaps in a line mean the value was unavailable, for example an absent optional or a missing array element.

The X axis shows the seconds before the newest sample, and **History** sets the time window.
**Pause**, or **Space** after clicking the plot, freezes it so you can zoom and pan with the mouse or touchpad.
**Reset view** or a double-click restores the full time window.

## MCAP Timeline

Start a recording with `cargo run -p mcap-replay -- recovered.mcap`. The tool starts
an embedded Zenoh router. Save the printed client configuration as `replay-client.json5`, then run the printed Twix command.
Use `--router <URI>` to connect the replay tool to an existing router instead, or
`--listen tcp/127.0.0.1:0` to allocate an available embedded-router port.

In Twix, open **+ → Timeline**. Dock it alongside other views or save it in a
layout. Its Blender-style view uses the full panel, with an adaptive time ruler,
shaded recording range, recording strip, and a blue playhead extending through
the grid. The panel header holds play/pause, start/end, and step buttons.
Hover buttons for their labels; **⋯** holds exact-time jumps, step size, and
**Copy timestamp**, which copies elapsed seconds as a decimal directly usable in **Jump to**. The popup stays open while editing; editing the jump time pauses playback. The step size is saved with the panel. Scrubbing follows input
immediately and updates a client-local playback cursor. Seeking pauses playback and
invalidates obsolete query results, including on backward seeks. Multiple Timeline
panels share one cursor; hiding or closing a Timeline does not stop playback.
Different Twix clients have independent playback. Connection failures offer a retry action.

Click or drag anywhere in the grid to scrub. Wheel/pinch zooms around the pointer;
middle-drag or Shift + wheel pans without seeking. **Frame all** or a double
middle-click restores the full recording. By default, with the timeline focused, **Space**
toggles playback (including after using the toolbar), **Left/Right** step (hold Shift for finer steps), **`,` / `.`** step backward/forward by exactly 2 ms, **Home/End**
jump to the bounds, and **F** frames all. Time labels are elapsed recording time,
not frame numbers. Each Timeline panel keeps an independent zoom/pan view.
These shortcuts are [rebindable](#keybindings); toolbar tooltips show the configured keys.

See [MCAP replay](https://github.com/HULKs/hulk/blob/main/tools/mcap-replay/README.md) for server setup and command-line options.

## Image Overlays

The Image panel defaults to `inputs/left_image`.
X5 NV12 topics use the capture time in the message metadata. ROS image topics use `.header.stamp`.
Overlays are available for the selected namespace's `inputs/left_image`. Enable **Object Detection** for labeled bounding boxes or **Pose Detection** for human skeletons. Both require an exact exposure timestamp.
Live looks back up to 200 ms and chooses the image with the most matching preferred inputs from enabled overlays. Ties favor the newest image. If no inputs match or the stream stalls, Twix shows the latest image.
Replay selects the newest image at or before the timeline cursor. Twix waits up to 200 ms for pending overlays, keeping that image and its deadline while playback advances. Seeking cancels the wait. Overlays use the image's acquisition time, including results published or logged later than the cursor.
Each overlay draws only against the displayed exposure. Late inputs can update overlays on the current image without decoding it again.
Seeking or changing the image topic, namespace, or backend clears the previous image and overlays until a new frame arrives. Changing overlays retains the image texture.
The Horizon overlay uses the latest `head_to_left_camera_pixel` calibration whose source timestamp is at or before the exposure. It interpolates camera poses from `robot_kinematics` and ground transforms from `ground_to_robot` at exposure time using their ROS-Z source timestamps. Each pair of samples must span at most 100 ms. A missing ground pose at either endpoint hides the horizon.

Enable **Overlays > Projected Field Lines** to project the field using `localization/estimate`, `head_to_left_camera_pixel`, and `robot_kinematics`. Kinematics must match or bracket the exposure within 200 ms. For the pose, Twix prefers an exact estimate, then the first estimate after the exposure, then the last before it, within 100 ms. The estimate must have a valid field pose in the tracking epoch and generation at exposure. Field associations that match the image timestamp, epoch, and generation add optional magenta residuals.

Live ingestion is independent of the UI frame rate. Shared histories are bounded by sample count and bytes; observations report when retention limits their coverage. Replay uses server-side indexes instead of accumulating panel histories. Image and overlay timestamp projections are developer-owned query declarations; legacy saved projection overrides are ignored. The Text panel always uses source time, as do other observations unless explicitly configured by code.

The Image panel's Overlays menu offers confidence controls for object and pose detections.
Bounding boxes default to `0.5` confidence and pose keypoints to `0.8`.
Values range from `0` to `1` and reset to their defaults when the overlay is toggled off and on or Twix is reopened.
These controls only filter the visualization; they do not change the detector or its published results.

### Adding an image overlay

Implement `ImageOverlay` in `tools/twix/src/panels/image/overlays/` and register the type in `ImageOverlays::new`.
In `bind(query)`, declare the overlay's inputs on the shared `FrameQuery` and return their typed handles as `Self::Inputs`. Only enabled overlays participate.
Use `query.prefer(topic::<T>("detections").exact())` to favor matching exposures in Live, or `query.include(...)` for inputs that should leave image selection unchanged.
Topics use source time by default. For a ROS-Z timestamp in the payload, use `topic::<T>("detections").timestamp(".time")?.exact()`. Relative topics resolve against the selected namespace.

In `decode(inputs, frame)`, read each handle with `frame.get(handle)?`. Single selections return `None` for missing or pending data. Return `Ok(Some(data))` to draw, `Ok(None)` when required data is absent, or an error for invalid data.
`paint()` draws the decoded data using the current settings. If an optional input fails, return the usable data and expose the error through `warning()`. The registry displays the warning in the menu and still calls `paint()`.
Optional `dropdown_ui()` controls appear beneath the overlay in the Overlays menu.
The registry owns enablement, persistence, and prepared data. Shared camera and localization helpers live in `panels/camera.rs` and `panels/localized_image.rs`.
The texture cache retains sample identity and pixels, not successful or failed wire payloads. Clearing the image topic releases the plan observation.
Both Live and replay use the same overlay declarations and preparation code.

## Keybindings

ROS-Z Twix reads keybindings from `hulks/twix-ros-z.toml`.
The default ROS-Z keybindings are:

| Key | Action |
| --- | --- |
| `C-t` | `open_split` |
| `C-T` | `open_tab` |
| `C-o` | `focus_namespace` |
| `C-p` | `focus_panel` |
| `C-f` | `focus_topic` |
| `C-h`, `C-Left` | `focus_left` |
| `C-j`, `C-Down` | `focus_below` |
| `C-k`, `C-Up` | `focus_above` |
| `C-l`, `C-Right` | `focus_right` |
| `C-w` | `close_tab` |
| `C-d` | `duplicate_tab` |
| `C-S-Backspace` | `close_all` |

Supported action names are `open_split`, `open_tab`, `focus_namespace`, `focus_panel`, `focus_topic`, `focus_left`, `focus_below`, `focus_above`, `focus_right`, `close_tab`, `duplicate_tab`, `close_all`, and `no_op`.

The following timeline actions are also supported. They apply only when the timeline or its toolbar has focus, not while editing a popup or another panel.

| Default key | Action |
| --- | --- |
| `Space` | `timeline_toggle_playback` |
| `ArrowLeft` | `timeline_step_backward` |
| `ArrowRight` | `timeline_step_forward` |
| `S-ArrowLeft` | `timeline_fine_step_backward` |
| `S-ArrowRight` | `timeline_fine_step_forward` |
| `Comma` | `timeline_nudge_backward` (2 ms) |
| `Period` | `timeline_nudge_forward` (2 ms) |
| `Home` | `timeline_start` |
| `End` | `timeline_end` |
| `f` | `timeline_frame_all` |

User bindings merge with the defaults by key. To move playback from Space to P, disable the old binding:

```toml
[keys]
Space = "no_op"
p = "timeline_toggle_playback"
```

Directional focus selects the nearest visible panel and outlines it.
Press `Tab` after moving focus to enter that panel's controls; subsequent `Tab` and `Shift-Tab` presses follow the normal control order.
