# ros-z-debug

Read live ROS topics or MCAP recordings through a `query::Connection`.
Its backend supplies the data and its cursor sets the reference time.
Call `observe` once, keep the observation, and call `snapshot()` on each update.
Relative names like `count` resolve under the supplied namespace.

During forward playback, `connection.cursor.advance(time)` preserves the cursor revision, so snapshots may lag behind the cursor.
Rewinding or seeking with `connection.cursor.set(Cursor::At(time))` to a new position invalidates earlier results immediately.

Run all four examples with `cargo test -p ros-z-debug --doc -- README.md`.
The shared helper in `examples/support/mod.rs` supplies an isolated live connection and publishes sample data until the returned callback reports `Ok(true)` or five seconds pass.

## Read one topic

```rust
# mod demo { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/support/mod.rs")); }
use ros_z_debug::query::topic;

demo::run(|connection| {
    let mut count = topic::<u64>("count").latest().observe(connection, "/robot")?;
    Ok(move || {
        if let Some(record) = count.snapshot()? {
            println!("{:?}: {}", record.effective_time, record.value);
            return Ok(true);
        }
        Ok(false)
    })
})?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

`topic::<T>(name)` uses publisher source time.
Use `.timestamp(".time")?` for a payload field encoded as `ros_z::time::Time` (`RosZTime`).
This changes `effective_time` for matching and preserves `source_time`.
Use `.latched()` to request transient-local durability from a compatible live publisher.

## Align several topics

Choose a primary source to set the frame time.
Register inputs before calling `observe`.
Each registration returns a copyable `Input<R>` for that query.

```rust
# mod demo { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/support/mod.rs")); }
use ros_z_debug::query::{frame, topic};
use std::time::Duration;

demo::run(|connection| {
    let ticks = topic::<u64>("ticks");
    let mut query = frame(ticks.source())
        .fallback(topic::<u64>("backup_ticks").source())
        .max_lag(Duration::from_millis(50));
    let count = query.require(topic::<u64>("count").latest());
    let events = query.prefer(topic::<u64>("events").exact());
    let trail = query.include(topic::<u64>("count").window(Duration::from_secs(1)));
    let mut observation = query.observe(connection, "/robot")?;
    Ok(move || {
        let Some(frame) = observation.snapshot()? else { return Ok(false) };
        for message in frame.diagnostics() {
            eprintln!("{message}");
        }
        if let Some(record) = frame.get(count)? {
            println!("{:?}: {} ({} samples)", frame.time(), record.value, frame.get(trail)?.len());
            println!("Event present: {}", frame.get(events)?.is_some());
            return Ok(true);
        }
        Ok(false)
    })
})?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

- `require` rejects primary times with no match.
  A required window needs at least one sample.
- `prefer` scores live candidates.
  Each distinct matching source and selector counts once.
- `include` attaches data without affecting the choice.

**Live:** Skip pending primaries and use the first with a fresh, eligible candidate.
Within `max_lag` (default 200 ms), the candidate with the most preferred matches wins; newest breaks ties.
If all streams have stalled, only their latest samples compete, and the newest eligible one wins.

**Fixed cursor:** Wait for a pending higher-priority primary before trying fallbacks.
Use the first usable primary's newest eligible sample at or before the cursor, ignoring preferences and live lag.

Use `frame(source).fallback_to_inputs()` to let the newest eligible input timestamp set the frame time when no live primary is fresh or no primary qualifies at the fixed cursor.

For example, ticks arrive at 100 and 130 ms, a count at 90 ms, and an event at 100 ms.
At 140 ms with 50 ms lag, live picks 100 ms for the exact event.
A fixed cursor at 140 ms picks 130 ms.
Both see the count at 90 ms.

## Add a layer

Register the layer's selector on the same `FrameQuery`, store its handle, and read it from the same `Frame` as the other layers.
For interpolation:

```rust
# mod demo { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/support/mod.rs")); }
use ros_z_debug::query::{Bracket, FrameQuery, Input, frame, topic};
use std::time::Duration;

type Heading = Input<Option<Bracket<f64>>>;

fn add_heading(query: &mut FrameQuery) -> Heading {
    query.include(topic::<f64>("heading").bracket(Duration::from_millis(40)))
}

demo::run(|connection| {
    let mut query = frame(topic::<u64>("ticks").source());
    let heading = add_heading(&mut query);
    let mut observation = query.observe(connection, "/robot")?;
    Ok(move || {
        if let Some(frame) = observation.snapshot()?
            && let Some(pair) = frame.get(heading)?
        {
            println!("{} to {}", pair.before.value, pair.after.value);
            return Ok(true);
        }
        Ok(false)
    })
})?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

Selectors use the primary's effective time `t` inside a frame and the cursor otherwise.
A single match returns `Option<Arc<SampleRecord<T>>>`.

| Selector | Match |
| --- | --- |
| `exact()` | At `t` |
| `latest()` | Latest at or before `t`, with no age limit |
| `before(d)` / `after(d)` | Closest strictly earlier / later sample within `d` |
| `nearest(d)` | Closest within `d` on either side; earlier wins ties |
| `window(d)` / `around(b, a)` | Chronological `Vec` of shared records in `[t-d, t]` / `[t-b, t+a]` |
| `bracket(d)` | `Option<Bracket<T>>` spanning `t` with total gap at most `d`; an exact match supplies both endpoints |

At 100 ms with samples at 90 and 110 ms, `nearest(10 ms)` picks 90 ms.
`bracket(20 ms)` returns both; `bracket(10 ms)` returns `None`.

## Inspect an unfamiliar topic

```rust
# mod demo { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/support/mod.rs")); }
use ros_z_debug::{dynamic_payload_to_json, query};
use std::time::Duration;

demo::run(|connection| {
    let mut counts = query::dynamic("count")
        .window(Duration::from_secs(2))
        .observe(connection, "/robot")?;
    Ok(move || {
        let records = counts.snapshot();
        for message in counts.diagnostics() {
            eprintln!("{message}");
        }
        if let Some(record) = records?.last() {
            println!("{}", dynamic_payload_to_json(&record.value, Default::default()));
            return Ok(true);
        }
        Ok(false)
    })
})?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

Dynamic `window` and `latest` use the backend schema and return `Arc<[Arc<SampleRecord<DynamicPayload>>]>`.
Pending or provisional updates reuse the last successful slice in the current revision, initially empty.
An explicit seek clears it.

A mixed window returns valid records and skips corrupt ones.
After `snapshot()`, check `diagnostics()` for skipped records, row truncation, live retention limits and dependency errors.
A corrupt `latest()` sample or a nonempty window with no decodable records returns `Err`.

## Missing data and limits

Standalone typed selectors return an empty selection while pending or stale.
For frame observations:

- `snapshot()` returns `Ok(None)` while pending or stale.
  A frame can also arrive with unresolved dependencies or inputs: check `frame.is_pending()`.
  With no eligible primary, `primary()` and `time()` both return `None`.
- Required source or selection failures propagate through `snapshot()`.
  Optional failures surface through `frame.get(input)` and `frame.diagnostics()`.
  `get` returns an empty selection for missing or pending inputs and errors for decoding failures or handles from another query.

Live retention defaults to 4,096 samples and 128 MiB per stream.
Each query shares a 4,096-row budget.
The primary uses one row.
Required inputs take priority over optional ones, with smaller selections first in each group.
Optional windows share the remaining rows fairly and keep their newest samples.
Exceeding the separate 32 MiB payload limit returns an error for the affected selection instead of shortening its window.
