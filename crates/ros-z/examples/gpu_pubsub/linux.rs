use std::{sync::Arc, time::Duration};

use color_eyre::eyre::{Result, bail, ensure, eyre};
use cudarc::driver::{CudaContext, CudaStream, sys};
use ros_z::{
    config::{RouterConfigBuilder, SessionConfigBuilder},
    gpu::{BufferDescriptor, BufferExporter, BufferImporter, PublisherNotFound},
    prelude::*,
};

#[path = "allocation.rs"]
mod allocation;

const ENDPOINT: &str = "tcp/127.0.0.1:17447";
const IMAGE: &str = "/gpu_probe/image";
const ACK: &str = "/gpu_probe/ack";
const RELEASE: &str = "/gpu_probe/release";
const DISCOVERY: Duration = Duration::from_secs(10);
const FRAME_BYTES: usize = 4 * 1024 * 1024;
const ZERO_BYTES: usize = FRAME_BYTES - 1;
type Images = [BufferDescriptor; 2];

#[tokio::main]
pub async fn main() -> Result<()> {
    color_eyre::install()?;
    tokio::time::timeout(Duration::from_secs(20), run()).await?
}

async fn run() -> Result<()> {
    let is_consumer = std::env::args().nth(1).as_deref() == Some("--consumer");
    let config = if is_consumer {
        SessionConfigBuilder::new()
            .with_router_endpoint(ENDPOINT)
            .with_override("mode", "client".into(), "Connect only to the probe router")
            .build_config()
    } else {
        RouterConfigBuilder::new()
            .with_listen_endpoint(ENDPOINT)
            .build_config()
    }
    .map_err(|error| eyre!(error))?;
    let builder = ContextBuilder::default().with_zenoh_config(config);
    let context = builder.build().await?;
    let role = if is_consumer { "consumer" } else { "producer" };
    let name = format!("gpu_probe_{role}");
    let node = context.create_node(name).build().await?;
    let stream = CudaContext::new(0)?.new_stream()?;
    if is_consumer {
        consumer(&node, stream).await
    } else {
        producer(&node, stream).await
    }
}

async fn producer(node: &Node, stream: Arc<CudaStream>) -> Result<()> {
    let images = node.publisher::<Images>(IMAGE).build().await?;
    let release = node.publisher::<bool>(RELEASE).build().await?;
    let ack = node.subscriber::<bool>(ACK).build().await?;
    let exporter = BufferExporter::new(images.entity().into())?;
    let mut child = tokio::process::Command::new(std::env::current_exe()?)
        .arg("--consumer")
        .kill_on_drop(true)
        .spawn()?;
    let ready = images.wait_for_subscribers(1, DISCOVERY).await;
    ensure!(ready, "missing image subscriber");
    let ready = release.wait_for_subscribers(1, DISCOVERY).await;
    ensure!(ready, "missing release subscriber");

    let written = allocation::produce(&exporter, &stream, FRAME_BYTES, 41)?;
    let zeroed = allocation::produce(&exporter, &stream, ZERO_BYTES, 0)?;
    let descriptors = [written.descriptor(), zeroed.descriptor()];
    images.publish(node.clock().now(), &descriptors).await?;
    ensure!(ack.recv().await?, "expected import acknowledgement");
    drop((written, zeroed));

    let importer = BufferImporter::new(stream);
    for descriptor in &descriptors {
        let unavailable = importer.import(descriptor)?.is_none();
        ensure!(unavailable, "dropped export still available");
    }
    drop(exporter);
    match importer.import(&descriptors[1]) {
        Err(error) if error.downcast_ref::<PublisherNotFound>().is_some() => {}
        Err(error) => return Err(error),
        Ok(_) => bail!("expected PublisherNotFound after exporter shutdown"),
    }
    release.publish(node.clock().now(), &true).await?;
    let status = child.wait().await?;
    ensure!(status.success(), "consumer failed: {status}");
    println!("PASS: ROS-Z cross-process GPU pub/sub; no pixel serialization");
    Ok(())
}

async fn consumer(node: &Node, stream: Arc<CudaStream>) -> Result<()> {
    let images = node.subscriber::<Images>(IMAGE).build().await?;
    let release = node.subscriber::<bool>(RELEASE).build().await?;
    let ack = node.publisher::<bool>(ACK).build().await?;
    let ready = ack.wait_for_subscribers(1, DISCOVERY).await;
    ensure!(ready, "missing ack subscriber");

    let [written, zeroed] = images.recv().await?;
    let other = BufferImporter::new(stream.context().new_stream()?);
    let importer = BufferImporter::new(stream);
    let import = |source: &BufferImporter, descriptor: &BufferDescriptor| {
        let unavailable = || eyre!("GPU allocation {} unavailable", descriptor.allocation);
        source.import(descriptor)?.ok_or_else(unavailable)
    };
    let first = import(&importer, &written)?;
    let second = import(&other, &written)?;
    let repeated = import(&importer, &written)?;
    let zeroed = import(&importer, &zeroed)?;
    // Safety: never use the pointer if the wrong stream is accepted.
    let wrong_stream = unsafe { first.device_ptr(other.stream()) };
    ensure!(wrong_stream.is_err(), "accepted wrong stream");
    ack.publish(node.clock().now(), &true).await?;
    ensure!(release.recv().await?, "expected exporter shutdown");

    let mut frame = vec![0; FRAME_BYTES];
    // Drop each import before reading the next.
    for (buffer, stream, size, expected) in [
        (first, importer.stream(), FRAME_BYTES, 41),
        (second, other.stream(), FRAME_BYTES, 41),
        (repeated, importer.stream(), FRAME_BYTES, 41),
        (zeroed, importer.stream(), ZERO_BYTES, 0),
    ] {
        ensure!(buffer.size() == size, "unexpected payload size");
        // Safety: query the live import on its own stream without reading its contents.
        unsafe {
            check_access(
                buffer.device_ptr(stream)?,
                stream,
                sys::CUmemAccess_flags::CU_MEM_ACCESS_FLAGS_PROT_READ,
            )?;
        }
        let frame = &mut frame[..size];
        frame.fill(!expected); // Expose skipped or partial copies on repeated reads.
        buffer.copy_to_host(frame)?;
        let matches = frame.iter().all(|&byte| byte == expected);
        ensure!(matches, "expected every GPU frame byte to be {expected}");
    }
    println!("PASS: wrong stream rejected; all imports outlive exports and exporter");
    Ok(())
}

/// # Safety
/// The address must be mapped in the current CUDA context for `stream`.
unsafe fn check_access(
    address: sys::CUdeviceptr,
    stream: &CudaStream,
    expected: sys::CUmemAccess_flags,
) -> Result<()> {
    let location = sys::CUmemLocation {
        type_: sys::CUmemLocationType::CU_MEM_LOCATION_TYPE_DEVICE,
        id: stream.context().ordinal() as i32,
    };
    let mut flags = 0;
    // Safety: the caller keeps the mapping live and both query arguments are local.
    unsafe { sys::cuMemGetAccess(&mut flags, &location, address).result()? };
    ensure!(
        flags == expected as u64,
        "expected {expected:?}, got flags {flags:#x}"
    );
    Ok(())
}
