# Same-host GPU messages

Enable `ros-z/gpu` on Linux. Link against `libcuda.so` or the CUDA Toolkit stub.
The NVIDIA driver is required at runtime.

ROS-Z sends a `BufferDescriptor` over Zenoh and shares the CUDA allocation
through a Unix socket. The data stays on the GPU.

Use only trusted processes on the same host, in the same network namespace
and with the same effective UID. A peer can remap the allocation writable.

## Usage

- **Producer:** Create the exporter with `BufferExporter::new(images.entity().into())?`,
  where `images` is the publisher. Allocate a writable buffer with
  `exporter.allocate(stream, size)?`. After writing, finish the buffer with
  `let exported = writable.finish()?;`. Publish
  `exported.descriptor()` and use `exported.buffer()` for local reads.
- **Consumer:** Call `BufferImporter::import()` with the descriptor. Skip the
  frame if the result is `Ok(None)`.

Keep both the exporter and each `ExportedGpuBuffer` alive until all intended
consumers have imported that buffer. Publish completion alone does not confirm
import. The example waits for an acknowledgement from the consumer.

Dropping an export makes new imports return `Ok(None)` while the exporter is
alive. Dropping the exporter makes new imports fail with `PublisherNotFound`.
Existing imports remain valid in both cases.

Keep buffers alive until GPU reads complete. See `device_ptr()` for safety requirements.

## Example

```sh
cargo run -p ros-z --features gpu --example gpu_pubsub
```
