# Same-host GPU messages

Enable `ros-z/gpu` on Linux. Link against `libcuda.so` or the CUDA Toolkit stub.
The NVIDIA driver is required at runtime.

ROS-Z sends a `BufferDescriptor` over Zenoh and shares the CUDA allocation
through a Unix socket. The data stays on the GPU.

Use only trusted processes on the same host, in the same network namespace
and with the same effective UID. A peer can remap the allocation writable.

## Usage

- **Producer:** Call `BufferExporter::allocate()`, write to the buffer, then
  call `finish()` and publish the returned descriptor.
- **Consumer:** Call `BufferImporter::import()` with the descriptor. Skip the
  frame if the result is `Ok(None)`.

Each exporter retains up to eight allocations totaling at most 128 MiB.
Imported buffers remain valid after eviction or exporter shutdown.

Keep buffers alive until GPU reads complete. See `device_ptr()` for safety requirements.

## Example

```sh
cargo run -p ros-z --features gpu --example gpu_pubsub
```
