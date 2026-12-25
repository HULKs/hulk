# Same-host GPU messages

Enable `ros-z/gpu` on Linux. ROS-Z topics carry a `BufferDescriptor`; an abstract
Unix socket transfers the CUDA allocation FD via `SCM_RIGHTS`. **Upgrade both
ends together:** v3 changes the descriptor and socket protocol. The descriptor
contains a random exporter endpoint (`[u8; 16]`), an allocation ID (`u64`) and
a logical byte length (`u64`). ROS-Z adds the abstract socket prefix internally.
There is no boot ID.

Peers must be on the same host and share a network namespace and effective UID.
No shared mount is needed. Trust same-UID peers: CUDA read-only permissions
protect only the local mapping. An FD holder can map the full allocation writable.
CUDA export and setting `FD_CLOEXEC` are separate operations, so a child spawned
concurrently can inherit the FD.

## Buffer lifecycle

1. `exporter.allocate(stream, size)?` on a `BufferExporter` returns a fresh
   `WritableGpuBuffer`. Arbitrary device pointers cannot be registered. Bind the
   allocation context and use unsafe `device_ptr()` only within the requested
   bytes on that exact stream. Exclude concurrent CUDA graph capture on it through
   `finish()` or drop. Never reuse the pointer afterward, even on failure.
   Dropping an unfinished buffer discards the frame.
2. `writable.finish()?` synchronizes the stream, makes the mapping read-only,
   registers the FD and returns `(Arc<GpuBuffer>, BufferDescriptor)`. Publish
   the descriptor in a typed message.
3. Create an importer with `BufferImporter::new(stream.clone())` and keep it
   across frames. For each descriptor,
   `importer.import(&descriptor)?` yields an optional read-only `GpuBuffer`.
   The exporter checks the descriptor's logical byte length against its record.
   The importer checks the reported capacity against local CUDA rounding.
   Size must be positive; capacity including padding may not exceed 128 MiB.
4. For either read-only mapping, unsafe `device_ptr(&stream)?` requires the exact
   stream used to allocate or import it. Read only `size()` bytes and keep the
   buffer alive through completion. Exclude concurrent graph capture during
   submission. Never capture either pointer in a graph, change permissions or
   free mappings yourself. Per-thread CUDA streams are unsupported.

`buffer.copy_to_host(&mut dst)?` synchronously copies the logical payload into
exactly `size()` bytes. CUDA may reject the copy during graph capture.

Each exporter retains FDs for its last eight finished allocations. Existing
imports survive eviction and exporter shutdown. Drop synchronizes before
unmapping; cleanup failure logs an error and leaks the stream reference and
remaining CUDA resources.

## Connections and import failures

Each importer caches one connection per exporter for up to eight distinct
endpoints. It selects the connection by descriptor endpoint, so interleaved
publishers can share an importer without reconnecting. Adding a ninth endpoint
evicts the least recently used connection.

Each exporter runs one `poll` worker and accepts up to 64 simultaneous
connections. After a successful exchange, an idle connection keeps its slot
until disconnect. At capacity, the exporter closes new connections.

Importer reads and writes have a 200 ms timeout. The exporter allows 200 ms
from acceptance to complete the first request. For later requests, the 200 ms
deadline starts when the worker reads the first bytes of a partial request.

- An expired ID or a disconnect during acquisition before any capacity bytes
  arrive returns `Ok(None)`, even if the FD arrived. After a disconnect, the
  next `import` for that endpoint reconnects.
- A partial capacity field (1–7 of 8 bytes) is an error. Malformed metadata,
  size mismatches, importer I/O timeouts and CUDA failures are also errors.
- A missing or refused socket returns an error downcastable to
  `ros_z::gpu::PublisherNotFound`.

There is no CPU fallback.

## Camera-free verification

On the target Orin, with permission to use the GPU:

```sh
cargo run -p ros-z --features gpu --example gpu_pubsub
```

The producer drops its mapping before starting the consumer (loopback port
17447). The consumer imports on two separate streams, repeats the import with
the first importer and checks that the first mapping rejects the wrong stream.
After exporter shutdown, a fresh importer must report `PublisherNotFound`.
The consumer reads all three imports, dropping the first before reading the
second. `cuMemGetAccess` verifies all four mappings are read-only.
