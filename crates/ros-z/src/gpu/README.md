# Same-host GPU messages

Enable `ros-z/gpu` on Linux. Link against `libcuda.so` or the CUDA Toolkit stub.
The NVIDIA driver is required at runtime.

ROS-Z sends a `BufferDescriptor` over Zenoh and shares the CUDA allocation
through a Unix socket. The data stays on the GPU.

Use only trusted processes on the same host, in the same network namespace
and with the same effective UID. A peer can remap the allocation writable.

## Usage

**Producer:** Bind the CUDA context and create a VMM allocation exportable as
a POSIX FD. Set `size` to the payload length and `mapped_size` to the exact
allocation capacity in bytes. Initialize every byte, including padding, and
synchronize all producer writes before exporting.

```rust
let exporter = BufferExporter::new(images.entity().into())?;
let registration = unsafe { exporter.export(handle, size, mapped_size)? };
```

Publish `registration.descriptor()`. The FD holds a reference, so you may
release your CUDA mapping and handle after export. Keep the exporter and
registration alive until all intended consumers have imported the allocation.

**Consumer:** Call `importer.import(&descriptor)` and skip `Ok(None)` frames.
Only the imported mapping is read-only. Keep it alive until GPU reads finish.

**Reuse:** Before writing to or reusing the allocation, drop all its registrations
and wait for all in-flight acquisitions to finish. Rule out future reads by
waiting for every consumer to finish GPU reads and drop all imports.
An import acknowledgement alone is insufficient.

```sh
cargo run -p ros-z --features gpu --example gpu_pubsub
```
